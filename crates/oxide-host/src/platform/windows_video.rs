//! Windows 11/10 DXGI Desktop Duplication + Media Foundation H.264 hardware/software encoder.

use super::{EncodedFrame, VideoCapturer};
use anyhow::{anyhow, Context};
use std::time::Instant;
use tracing::{debug, info, warn};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator, IMFSample,
    IMFTransform, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFCreateDXGIDeviceManager,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFStartup, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_REGISTER_TYPE_INFO, MFSTARTUP_NOSOCKET, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED,
};

const ME_TRANSFORM_NEED_INPUT: u32 = 600;
const ME_TRANSFORM_HAVE_OUTPUT: u32 = 601;

// `eAVEncH264VProfile_Main` = 77
const H264_PROFILE_MAIN: u32 = 77;
// `CODECAPI_AVEncCommonRateControlMode` = {1c0608e9-370c-4710-8a58-cb6181c42423}
const CODECAPI_RATE_CONTROL_MODE: GUID = GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
// `CODECAPI_AVEncMPVDefaultBPictureCount` = {8d390aac-dc5c-4200-b57f-814d04babab2}
const CODECAPI_B_PICTURE_COUNT: GUID = GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
// `CODECAPI_AVEncVideoForceKeyFrame` = {398c1b98-8353-475a-9ef2-8f265d260345}
const CODECAPI_FORCE_KEYFRAME: GUID = GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);

/// Captures the Windows desktop via DXGI Desktop Duplication and encodes H.264 via Media Foundation.
pub struct DxgiMfCapturer {
    display_idx: u32,
    width: u32,
    height: u32,
    target_fps: u32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: Option<IDXGIOutputDuplication>,
    staging: ID3D11Texture2D,
    nv12_buf: Vec<u8>,
    encoder: MfH264Encoder,
    started_at: Instant,
    frame_idx: u64,
    force_idr: bool,
}

// D3D11/MF COM interfaces used exclusively from the dedicated capture thread.
unsafe impl Send for DxgiMfCapturer {}

impl DxgiMfCapturer {
    pub fn new(display_idx: u32, target_fps: u32, bitrate_kbps: u32) -> anyhow::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .context("MFStartup failed")?;

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice failed")?;

            let device = device.ok_or_else(|| anyhow!("missing D3D11 device"))?;
            let context = context.ok_or_else(|| anyhow!("missing D3D11 context"))?;

            let (duplication, width, height) = create_duplication(&device, display_idx)?;
            let staging = create_staging_texture(&device, width, height)?;
            let encoder = MfH264Encoder::new(&device, width, height, target_fps, bitrate_kbps)?;

            info!(display_idx, width, height, target_fps, bitrate_kbps, "DXGI + Media Foundation H.264 pipeline ready");

            Ok(Self {
                display_idx,
                width,
                height,
                target_fps: target_fps.max(1),
                device,
                context,
                duplication: Some(duplication),
                staging,
                nv12_buf: vec![0u8; (width as usize * height as usize * 3) / 2],
                encoder,
                started_at: Instant::now(),
                frame_idx: 0,
                force_idr: true,
            })
        }
    }

    fn recreate_duplication(&mut self) -> anyhow::Result<()> {
        self.duplication = None;
        let (dupl, w, h) = unsafe { create_duplication(&self.device, self.display_idx)? };
        if w != self.width || h != self.height {
            self.width = w;
            self.height = h;
            self.staging = unsafe { create_staging_texture(&self.device, w, h)? };
            self.nv12_buf.resize((w as usize * h as usize * 3) / 2, 0);
        }
        self.duplication = Some(dupl);
        self.force_idr = true;
        Ok(())
    }
}

impl VideoCapturer for DxgiMfCapturer {
    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn request_idr(&mut self) {
        self.force_idr = true;
    }

    fn next_frame(&mut self, timeout_ms: u32) -> anyhow::Result<Option<EncodedFrame>> {
        if self.duplication.is_none() {
            if let Err(err) = self.recreate_duplication() {
                debug!(error = %err, "waiting to recreate DXGI output duplication");
                std::thread::sleep(std::time::Duration::from_millis(50));
                return Ok(None);
            }
        }

        let dupl = self.duplication.as_ref().unwrap().clone();
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;

        let acquire_res = unsafe { dupl.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource) };
        match acquire_res {
            Ok(()) => {}
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                return Ok(None);
            }
            Err(err) if err.code() == DXGI_ERROR_ACCESS_LOST => {
                warn!("DXGI_ERROR_ACCESS_LOST (UAC / fullscreen mode switch); recreating duplication");
                self.duplication = None;
                return Ok(None);
            }
            Err(err) => return Err(err.into()),
        }

        let process_res = (|| -> anyhow::Result<Option<EncodedFrame>> {
            let Some(res) = resource else {
                return Ok(None);
            };
            let tex: ID3D11Texture2D = res.cast()?;
            unsafe {
                self.context.CopyResource(&self.staging, &tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let slice = std::slice::from_raw_parts(
                    mapped.pData as *const u8,
                    mapped.RowPitch as usize * self.height as usize,
                );
                bgra_to_nv12(
                    slice,
                    mapped.RowPitch as usize,
                    self.width as usize,
                    self.height as usize,
                    &mut self.nv12_buf,
                );
                self.context.Unmap(&self.staging, 0);
            }

            let timestamp_hns = (self.frame_idx as i64) * (10_000_000 / self.target_fps as i64);
            let frame_dur_hns = 10_000_000 / self.target_fps as i64;
            let force_kf = self.force_idr;
            self.force_idr = false;
            self.frame_idx += 1;

            let encoded = self
                .encoder
                .encode_nv12(&self.nv12_buf, timestamp_hns, frame_dur_hns, force_kf)?;

            Ok(encoded.map(|(data, is_keyframe)| EncodedFrame {
                is_keyframe,
                timestamp_us: self.started_at.elapsed().as_micros() as u64,
                data,
            }))
        })();

        unsafe {
            let _ = dupl.ReleaseFrame();
        }
        process_res
    }
}

unsafe fn create_duplication(
    device: &ID3D11Device,
    display_idx: u32,
) -> anyhow::Result<(IDXGIOutputDuplication, u32, u32)> {
    let dxgi_device: IDXGIDevice = device.cast()?;
    let adapter = dxgi_device.GetAdapter()?;
    let output = adapter.EnumOutputs(display_idx).with_context(|| {
        format!("display index {display_idx} not found on primary DXGI adapter")
    })?;
    let desc = output.GetDesc()?;
    let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).unsigned_abs();
    let height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).unsigned_abs();
    let output1: IDXGIOutput1 = output.cast()?;
    let dupl = output1.DuplicateOutput(device)?;
    Ok((dupl, width, height))
}

unsafe fn create_staging_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> anyhow::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut tex = None;
    device.CreateTexture2D(&desc, None, Some(&mut tex))?;
    tex.ok_or_else(|| anyhow!("CreateTexture2D staging failed"))
}

struct MfH264Encoder {
    transform: IMFTransform,
    is_async: bool,
    pending_need_input: usize,
    event_gen: Option<IMFMediaEventGenerator>,
    _dxgi_mgr: IMFDXGIDeviceManager,
}

impl MfH264Encoder {
    unsafe fn new(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> anyhow::Result<Self> {
        let mut reset_token = 0u32;
        let mut dxgi_mgr = None;
        MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_mgr)?;
        let dxgi_mgr = dxgi_mgr.ok_or_else(|| anyhow!("MFCreateDXGIDeviceManager failed"))?;
        dxgi_mgr.ResetDevice(device, reset_token)?;

        let (transform, is_async) = activate_h264_encoder()?;

        // Configure low-latency attributes if supported by the MFT.
        if let Ok(attrs) = transform.GetAttributes() {
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let _ = attrs.SetUINT32(&CODECAPI_B_PICTURE_COUNT, 0);
            let _ = attrs.SetUINT32(&CODECAPI_RATE_CONTROL_MODE, 0); // CBR
            if is_async {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            }
        }

        let _ = transform.ProcessMessage(
            windows::Win32::Media::MediaFoundation::MFT_MESSAGE_SET_D3D_MANAGER,
            &dxgi_mgr as *const _ as usize,
        );

        let out_type = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_MAIN)?;
        transform.SetOutputType(0, &out_type, 0)?;

        let in_type = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform.SetInputType(0, &in_type, 0)?;

        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        let event_gen = if is_async {
            Some(transform.cast::<IMFMediaEventGenerator>()?)
        } else {
            None
        };

        Ok(Self {
            transform,
            is_async,
            pending_need_input: 0,
            event_gen,
            _dxgi_mgr: dxgi_mgr,
        })
    }

    fn encode_nv12(
        &mut self,
        nv12: &[u8],
        timestamp_hns: i64,
        duration_hns: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Option<(Vec<u8>, bool)>> {
        unsafe {
            if force_keyframe {
                if let Ok(attrs) = self.transform.GetAttributes() {
                    let _ = attrs.SetUINT32(&CODECAPI_FORCE_KEYFRAME, 1);
                }
            }

            let mut buffered_output = None;
            if self.is_async {
                if let Some(gen) = self.event_gen.clone() {
                    while self.pending_need_input == 0 {
                        let ev = gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
                        let kind = ev.GetType()?;
                        if kind == ME_TRANSFORM_NEED_INPUT {
                            self.pending_need_input += 1;
                        } else if kind == ME_TRANSFORM_HAVE_OUTPUT {
                            if let Some(out) = self.drain_output()? {
                                buffered_output = Some(out);
                            }
                        }
                    }
                    self.pending_need_input -= 1;
                }
            }

            let sample = MFCreateSample()?;
            let mem_buf: IMFMediaBuffer = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            mem_buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
            mem_buf.Unlock()?;
            mem_buf.SetCurrentLength(nv12.len() as u32)?;
            sample.AddBuffer(&mem_buf)?;
            sample.SetSampleTime(timestamp_hns)?;
            sample.SetSampleDuration(duration_hns)?;

            self.transform.ProcessInput(0, &sample, 0)?;

            if self.is_async {
                if let Some(gen) = self.event_gen.clone() {
                    loop {
                        let ev = gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
                        let kind = ev.GetType()?;
                        if kind == ME_TRANSFORM_HAVE_OUTPUT {
                            return self.drain_output();
                        }
                        if kind == ME_TRANSFORM_NEED_INPUT {
                            // Encoder wants another priming frame before emitting output.
                            self.pending_need_input += 1;
                            return Ok(buffered_output);
                        }
                    }
                }
            }

            self.drain_output()
        }
    }

    unsafe fn drain_output(&self) -> anyhow::Result<Option<(Vec<u8>, bool)>> {
        let mut out_info = self.transform.GetOutputStreamInfo(0)?;
        let alloc_sample = (out_info.dwFlags & 0x0000_0100) == 0; // MFT_OUTPUT_STREAM_PROVIDES_SAMPLES

        let mut output_sample: Option<IMFSample> = if alloc_sample {
            let s = MFCreateSample()?;
            let buf = MFCreateMemoryBuffer(out_info.cbSize.max(512 * 1024))?;
            s.AddBuffer(&buf)?;
            Some(s)
        } else {
            None
        };

        let mut out_buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(output_sample.take()),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        }];

        let mut status = 0u32;
        let res = self.transform.ProcessOutput(0, &mut out_buffers, &mut status);

        let sample_opt = std::mem::ManuallyDrop::into_inner(std::ptr::read(&out_buffers[0].pSample));
        let _events_opt =
            std::mem::ManuallyDrop::into_inner(std::ptr::read(&out_buffers[0].pEvents));

        match res {
            Ok(()) => {}
            Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                out_info = self.transform.GetOutputStreamInfo(0)?;
                let _ = out_info;
                return Ok(None);
            }
            Err(err) => return Err(err.into()),
        }

        let Some(sample) = sample_opt else {
            return Ok(None);
        };
        let is_keyframe = sample
            .GetUINT32(&MFSampleExtension_CleanPoint)
            .map(|v| v != 0)
            .unwrap_or(false);

        let buf = sample.ConvertToContiguousBuffer()?;
        let mut ptr = std::ptr::null_mut();
        let mut cur_len = 0u32;
        buf.Lock(&mut ptr, None, Some(&mut cur_len))?;
        let data = std::slice::from_raw_parts(ptr, cur_len as usize).to_vec();
        buf.Unlock()?;

        Ok(Some((data, is_keyframe)))
    }
}

impl Drop for MfH264Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

unsafe fn activate_h264_encoder() -> anyhow::Result<(IMFTransform, bool)> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };

    for (flags, label) in [
        (
            MFT_ENUM_FLAG_HARDWARE
                | MFT_ENUM_FLAG_ASYNCMFT
                | MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_SORTANDFILTER,
            "hardware",
        ),
        (
            MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_ASYNCMFT
                | MFT_ENUM_FLAG_LOCALMFT
                | MFT_ENUM_FLAG_SORTANDFILTER,
            "software-fallback",
        ),
    ] {
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input),
            Some(&output),
            &mut activates,
            &mut count,
        )
        .is_ok()
            && count > 0
            && !activates.is_null()
        {
            let slice = std::slice::from_raw_parts(activates, count as usize);
            let mut chosen = None;
            for item in slice {
                if let Some(act) = item {
                    let is_async = act
                        .GetUINT32(&MF_TRANSFORM_ASYNC)
                        .map(|v| v != 0)
                        .unwrap_or(false);
                    if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                        let mut name_ptr = PWSTR::null();
                        let mut name_len = 0u32;
                        let name = if act
                            .GetAllocatedString(
                                &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute,
                                &mut name_ptr,
                                &mut name_len,
                            )
                            .is_ok()
                        {
                            let s = name_ptr.to_string().unwrap_or_default();
                            CoTaskMemFree(Some(name_ptr.0 as _));
                            s
                        } else {
                            "unknown-mft".into()
                        };
                        info!(encoder = %name, mode = label, is_async, "activated Media Foundation H.264 encoder");
                        chosen = Some((mft, is_async));
                        break;
                    }
                }
            }
            CoTaskMemFree(Some(activates as _));
            if let Some(res) = chosen {
                return Ok(res);
            }
        }
    }

    Err(anyhow!("no Media Foundation H.264 encoder MFT found"))
}

#[inline]
fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

/// Fast BT.601 BGRA-to-NV12 conversion (Y plane + interleaved 2x2 subsampled UV plane).
fn bgra_to_nv12(bgra: &[u8], stride: usize, width: usize, height: usize, out_nv12: &mut [u8]) {
    let y_len = width * height;
    let (y_plane, uv_plane) = out_nv12.split_at_mut(y_len);

    for y in 0..height {
        let row = &bgra[y * stride..y * stride + width * 4];
        let y_row = &mut y_plane[y * width..(y + 1) * width];
        for x in 0..width {
            let b = row[x * 4] as i32;
            let g = row[x * 4 + 1] as i32;
            let r = row[x * 4 + 2] as i32;
            y_row[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
        }

        if y % 2 == 0 && (y + 1) < height {
            let uv_row = &mut uv_plane[(y / 2) * width..(y / 2 + 1) * width];
            for x in (0..width).step_by(2) {
                let b = row[x * 4] as i32;
                let g = row[x * 4 + 1] as i32;
                let r = row[x * 4 + 2] as i32;
                let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                uv_row[x] = u;
                if x + 1 < width {
                    uv_row[x + 1] = v;
                }
            }
        }
    }
}

// Keep unused import lint quiet if PWSTR is only used via GetAllocatedString
#[allow(dead_code)]
fn _pwstr_marker(_: PWSTR) {}
