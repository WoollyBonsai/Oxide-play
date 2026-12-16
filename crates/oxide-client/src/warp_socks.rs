//! SOCKS5 `UDP ASSOCIATE` socket adapter for `quinn` QUIC transport and WARP DNS lookups.

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

/// Encode a datagram payload with an RFC 1928 SOCKS5 UDP request header (`FRAG = 0`).
pub fn encode_socks5_udp_packet(dest: SocketAddr, payload: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&[0x00, 0x00, 0x00]); // RSV(2), FRAG=0
    match dest {
        SocketAddr::V4(v4) => {
            out.push(0x01);
            out.extend_from_slice(&v4.ip().octets());
            out.extend_from_slice(&v4.port().to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            out.push(0x04);
            out.extend_from_slice(&v6.ip().octets());
            out.extend_from_slice(&v6.port().to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
}

/// Decode an RFC 1928 SOCKS5 UDP packet, returning `(remote_addr, payload)` when unfragmented.
pub fn decode_socks5_udp_packet(pkt: &[u8]) -> Option<(SocketAddr, &[u8])> {
    if pkt.len() < 4 || pkt[2] != 0x00 {
        return None;
    }
    match pkt[3] {
        0x01 => {
            if pkt.len() < 10 {
                return None;
            }
            let ip = Ipv4Addr::new(pkt[4], pkt[5], pkt[6], pkt[7]);
            let port = u16::from_be_bytes([pkt[8], pkt[9]]);
            Some((SocketAddr::V4(SocketAddrV4::new(ip, port)), &pkt[10..]))
        }
        0x04 => {
            if pkt.len() < 22 {
                return None;
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&pkt[4..20]);
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([pkt[20], pkt[21]]);
            Some((SocketAddr::V6(SocketAddrV6::new(ip, port, 0, 0)), &pkt[22..]))
        }
        _ => None,
    }
}

/// Perform a SOCKS5 `TCP CONNECT` probe through `socks_addr` to verify tunnel connectivity.
pub async fn probe_socks5_tcp_connect(
    socks_addr: SocketAddr,
    target_host: &str,
    target_port: u16,
) -> anyhow::Result<()> {
    let mut tcp = TcpStream::connect(socks_addr).await?;
    tcp.write_all(&[0x05, 0x01, 0x00]).await?;
    let mut greet = [0u8; 2];
    tcp.read_exact(&mut greet).await?;
    anyhow::ensure!(
        greet == [0x05, 0x00],
        "SOCKS5 auth negotiation rejected: {greet:?}"
    );

    let host_bytes = target_host.as_bytes();
    anyhow::ensure!(
        !host_bytes.is_empty() && host_bytes.len() <= 255,
        "invalid SOCKS5 target host length"
    );

    let mut req = Vec::with_capacity(7 + host_bytes.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8]);
    req.extend_from_slice(host_bytes);
    req.extend_from_slice(&target_port.to_be_bytes());
    tcp.write_all(&req).await?;

    read_socks5_reply(&mut tcp, socks_addr).await?;
    Ok(())
}

async fn read_socks5_reply(tcp: &mut TcpStream, proxy_addr: SocketAddr) -> anyhow::Result<SocketAddr> {
    let mut hdr = [0u8; 4];
    tcp.read_exact(&mut hdr).await?;
    anyhow::ensure!(hdr[0] == 0x05, "unexpected SOCKS version {}", hdr[0]);
    anyhow::ensure!(
        hdr[1] == 0x00,
        "SOCKS5 request rejected with reply code {}",
        hdr[1]
    );

    let mut bind_ip = match hdr[3] {
        0x01 => {
            let mut ip = [0u8; 4];
            tcp.read_exact(&mut ip).await?;
            IpAddr::V4(Ipv4Addr::from(ip))
        }
        0x04 => {
            let mut ip = [0u8; 16];
            tcp.read_exact(&mut ip).await?;
            IpAddr::V6(Ipv6Addr::from(ip))
        }
        0x03 => {
            let mut len = [0u8; 1];
            tcp.read_exact(&mut len).await?;
            let mut dom = vec![0u8; len[0] as usize];
            tcp.read_exact(&mut dom).await?;
            proxy_addr.ip()
        }
        other => anyhow::bail!("unsupported SOCKS5 ATYP {other}"),
    };

    let mut port_buf = [0u8; 2];
    tcp.read_exact(&mut port_buf).await?;
    let port = u16::from_be_bytes(port_buf);
    if bind_ip.is_unspecified() {
        bind_ip = proxy_addr.ip();
    }
    Ok(SocketAddr::new(bind_ip, port))
}

/// QUIC `AsyncUdpSocket` implementation tunneling datagrams via a SOCKS5 `UDP ASSOCIATE` relay.
#[derive(Debug)]
pub struct Socks5UdpSocket {
    udp: UdpSocket,
    relay_addr: SocketAddr,
    // RFC 1928 requires keeping the TCP association open for the lifetime of the UDP relay.
    _control_tcp: TcpStream,
}

impl Socks5UdpSocket {
    /// Open a local UDP socket, establish a SOCKS5 `UDP ASSOCIATE` session with `socks_addr`,
    /// and bind the local IP:port to the association (required by `usque`).
    pub async fn connect(socks_addr: SocketAddr) -> anyhow::Result<Arc<Self>> {
        let bind_ip = if socks_addr.is_ipv6() {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        let udp = UdpSocket::bind(SocketAddr::new(bind_ip, 0)).await?;
        let local_udp = udp.local_addr()?;

        let mut tcp = TcpStream::connect(socks_addr).await?;
        tcp.set_nodelay(true)?;
        tcp.write_all(&[0x05, 0x01, 0x00]).await?;
        let mut greet = [0u8; 2];
        tcp.read_exact(&mut greet).await?;
        anyhow::ensure!(
            greet == [0x05, 0x00],
            "SOCKS5 handshake rejected by {socks_addr}: {greet:?}"
        );

        let mut req = Vec::with_capacity(22);
        req.extend_from_slice(&[0x05, 0x03, 0x00]); // VER=5, CMD=UDP ASSOCIATE, RSV=0
        match local_udp {
            SocketAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.ip().octets());
                req.extend_from_slice(&v4.port().to_be_bytes());
            }
            SocketAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.ip().octets());
                req.extend_from_slice(&v6.port().to_be_bytes());
            }
        }
        tcp.write_all(&req).await?;

        let relay_addr = read_socks5_reply(&mut tcp, socks_addr).await?;
        Ok(Arc::new(Self {
            udp,
            relay_addr,
            _control_tcp: tcp,
        }))
    }
}

type WritableFut = Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>;

struct SocksUdpPoller {
    socket: Arc<Socks5UdpSocket>,
    fut: Option<WritableFut>,
}

impl std::fmt::Debug for SocksUdpPoller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocksUdpPoller").finish_non_exhaustive()
    }
}

impl UdpPoller for SocksUdpPoller {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.fut.is_none() {
            let sock = Arc::clone(&self.socket);
            self.fut = Some(Box::pin(async move { sock.udp.writable().await }));
        }
        let res = self.fut.as_mut().unwrap().as_mut().poll(cx);
        if res.is_ready() {
            self.fut = None;
        }
        res
    }
}

impl AsyncUdpSocket for Socks5UdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(SocksUdpPoller {
            socket: self,
            fut: None,
        })
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let mut pkt = Vec::with_capacity(22 + transmit.contents.len());
        match transmit.segment_size {
            Some(seg) if seg > 0 => {
                for chunk in transmit.contents.chunks(seg) {
                    encode_socks5_udp_packet(transmit.destination, chunk, &mut pkt);
                    self.udp.try_send_to(&pkt, self.relay_addr)?;
                }
                Ok(())
            }
            _ => {
                encode_socks5_udp_packet(transmit.destination, transmit.contents, &mut pkt);
                self.udp.try_send_to(&pkt, self.relay_addr)?;
                Ok(())
            }
        }
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        if bufs.is_empty() || meta.is_empty() {
            return Poll::Ready(Ok(0));
        }

        let mut raw = [0u8; 4096];
        loop {
            ready!(self.udp.poll_recv_ready(cx))?;
            match self.udp.try_recv_from(&mut raw) {
                Ok((n, _src)) => {
                    if let Some((peer_addr, payload)) = decode_socks5_udp_packet(&raw[..n]) {
                        let copy_len = payload.len().min(bufs[0].len());
                        bufs[0][..copy_len].copy_from_slice(&payload[..copy_len]);
                        meta[0] = RecvMeta {
                            addr: peer_addr,
                            len: copy_len,
                            stride: copy_len,
                            ecn: None,
                            dst_ip: None,
                        };
                        return Poll::Ready(Ok(1));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Poll::Ready(Err(err)),
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.udp.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        true
    }
}

/// Resolve a hostname to an `IpAddr` via `1.1.1.1:53` over SOCKS5 UDP (or literal IP directly).
pub async fn resolve_host_via_socks5_dns(
    socks_addr: SocketAddr,
    host: &str,
) -> anyhow::Result<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ip);
    }

    let sock = Socks5UdpSocket::connect(socks_addr).await?;
    let dns_server = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 53);
    let query = build_dns_a_query(host)?;
    let mut pkt = Vec::with_capacity(22 + query.len());
    encode_socks5_udp_packet(dns_server, &query, &mut pkt);
    sock.udp.send_to(&pkt, sock.relay_addr).await?;

    let mut raw = [0u8; 1500];
    let recv_res = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        sock.udp.recv_from(&mut raw),
    )
    .await;

    if let Ok(Ok((n, _))) = recv_res {
        if let Some((_, dns_resp)) = decode_socks5_udp_packet(&raw[..n]) {
            if let Some(ip) = parse_dns_first_a_record(dns_resp) {
                return Ok(IpAddr::V4(ip));
            }
        }
    }

    // Fallback to OS resolver if DNS-over-WARP returned no A record (e.g., local LAN hostname).
    let addr = tokio::net::lookup_host((host, 0))
        .await?
        .next()
        .ok_or_else(|| anyhow::anyhow!("could not resolve host '{host}'"))?;
    Ok(addr.ip())
}

fn build_dns_a_query(host: &str) -> anyhow::Result<Vec<u8>> {
    let mut q = Vec::with_capacity(64);
    q.extend_from_slice(&[0x4F, 0x58]); // ID = "OX"
    q.extend_from_slice(&[0x01, 0x00]); // Standard query, recursion desired
    q.extend_from_slice(&[0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]); // QDCOUNT=1
    for label in host.trim_end_matches('.').split('.') {
        anyhow::ensure!(
            !label.is_empty() && label.len() <= 63,
            "invalid DNS hostname '{host}'"
        );
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0x00);
    q.extend_from_slice(&[0x00, 0x01]); // QTYPE = A
    q.extend_from_slice(&[0x00, 0x01]); // QCLASS = IN
    Ok(q)
}

fn parse_dns_first_a_record(resp: &[u8]) -> Option<Ipv4Addr> {
    if resp.len() < 12 || resp[0..2] != [0x4F, 0x58] {
        return None;
    }
    let qdcount = u16::from_be_bytes([resp[4], resp[5]]) as usize;
    let ancount = u16::from_be_bytes([resp[6], resp[7]]) as usize;
    let mut pos = 12usize;

    for _ in 0..qdcount {
        pos = skip_dns_name(resp, pos)?;
        pos = pos.checked_add(4)?;
        if pos > resp.len() {
            return None;
        }
    }

    for _ in 0..ancount {
        pos = skip_dns_name(resp, pos)?;
        if pos + 10 > resp.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([resp[pos], resp[pos + 1]]);
        let rdlen = u16::from_be_bytes([resp[pos + 8], resp[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > resp.len() {
            return None;
        }
        if rtype == 1 && rdlen == 4 {
            return Some(Ipv4Addr::new(
                resp[pos],
                resp[pos + 1],
                resp[pos + 2],
                resp[pos + 3],
            ));
        }
        pos += rdlen;
    }
    None
}

fn skip_dns_name(buf: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *buf.get(pos)?;
        if len == 0 {
            return Some(pos + 1);
        }
        if (len & 0xC0) == 0xC0 {
            return if pos + 2 <= buf.len() {
                Some(pos + 2)
            } else {
                None
            };
        }
        pos = pos.checked_add(1 + len as usize)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn socks5_udp_header_roundtrip_v4_and_v6() {
        let payload = b"oxide-quic-packet";
        let v4: SocketAddr = "203.0.113.7:48010".parse().unwrap();
        let mut buf = Vec::new();
        encode_socks5_udp_packet(v4, payload, &mut buf);
        let (addr, out) = decode_socks5_udp_packet(&buf).expect("decode v4");
        assert_eq!(addr, v4);
        assert_eq!(out, payload);

        let v6: SocketAddr = "[2001:db8::1]:48010".parse().unwrap();
        encode_socks5_udp_packet(v6, payload, &mut buf);
        let (addr6, out6) = decode_socks5_udp_packet(&buf).expect("decode v6");
        assert_eq!(addr6, v6);
        assert_eq!(out6, payload);

        // Fragmented packets must be ignored.
        buf[2] = 0x01;
        assert!(decode_socks5_udp_packet(&buf).is_none());
    }

    #[tokio::test]
    async fn socks5_udp_associate_and_quinn_echo_roundtrip() {
        // Spin up a minimal mock SOCKS5 UDP relay + a target QUIC server on localhost.
        let target_identity = oxide_protocol::generate_self_signed(vec!["localhost".into()]).unwrap();
        let target_fp = target_identity.fingerprint;
        let server_cfg = oxide_protocol::build_server_config(&target_identity).unwrap();
        let server_ep = quinn::Endpoint::server(server_cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
        let target_addr = server_ep.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            let incoming = server_ep.accept().await.unwrap();
            let conn = incoming.await.unwrap();
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
            let mut msg = [0u8; 4];
            recv.read_exact(&mut msg).await.unwrap();
            send.write_all(&msg).await.unwrap();
            let _ = send.finish();
            conn.closed().await;
        });

        let socks_tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks_addr = socks_tcp.local_addr().unwrap();
        let relay_udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let relay_addr = relay_udp.local_addr().unwrap();

        let proxy_task = tokio::spawn(async move {
            let (mut ctrl, _) = socks_tcp.accept().await.unwrap();
            let mut greet = [0u8; 3];
            ctrl.read_exact(&mut greet).await.unwrap();
            ctrl.write_all(&[0x05, 0x00]).await.unwrap();

            let mut req = [0u8; 10];
            ctrl.read_exact(&mut req).await.unwrap();
            assert_eq!(&req[..4], &[0x05, 0x03, 0x00, 0x01]);
            let client_ip = Ipv4Addr::new(req[4], req[5], req[6], req[7]);
            let client_port = u16::from_be_bytes([req[8], req[9]]);
            let client_udp = SocketAddr::new(IpAddr::V4(client_ip), client_port);

            let ip_oct = match relay_addr.ip() {
                IpAddr::V4(v4) => v4.octets(),
                _ => unreachable!(),
            };
            let mut rep = vec![0x05, 0x00, 0x00, 0x01];
            rep.extend_from_slice(&ip_oct);
            rep.extend_from_slice(&relay_addr.port().to_be_bytes());
            ctrl.write_all(&rep).await.unwrap();

            let upstream_udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let r1 = Arc::clone(&relay_udp);
            let u1 = Arc::clone(&upstream_udp);
            let fwd = tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok((n, _)) = r1.recv_from(&mut buf).await {
                    if let Some((dest, payload)) = decode_socks5_udp_packet(&buf[..n]) {
                        let _ = u1.send_to(payload, dest).await;
                    }
                }
            });
            let r2 = Arc::clone(&relay_udp);
            let u2 = Arc::clone(&upstream_udp);
            let bwd = tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let mut pkt = Vec::new();
                while let Ok((n, src)) = u2.recv_from(&mut buf).await {
                    encode_socks5_udp_packet(src, &buf[..n], &mut pkt);
                    let _ = r2.send_to(&pkt, client_udp).await;
                }
            });

            let mut drain = [0u8; 16];
            let _ = ctrl.read(&mut drain).await;
            fwd.abort();
            bwd.abort();
        });

        let sock = Socks5UdpSocket::connect(socks_addr).await.unwrap();
        let (ep, observed) = oxide_protocol::bind_client_endpoint_with_socket(
            sock,
            Some(target_fp),
            None,
        )
        .unwrap();
        let conn = ep.connect(target_addr, "localhost").unwrap().await.unwrap();
        assert_eq!(observed.lock().unwrap().unwrap(), target_fp);
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        send.write_all(b"PING").await.unwrap();
        let mut resp = [0u8; 4];
        recv.read_exact(&mut resp).await.unwrap();
        assert_eq!(&resp, b"PING");
        conn.close(0u32.into(), b"ok");
        ep.wait_idle().await;

        proxy_task.abort();
        server_task.await.unwrap();
    }
}
