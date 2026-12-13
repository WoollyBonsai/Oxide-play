//! Native Windows Media Foundation hardware/DXVA H.264 & HEVC video decoder emitting NV12 planes.

use crate::decoder::{DecodedFrame, DecodedPixels};
use anyhow::{anyhow, Context};
use oxide_protocol::VideoCodec;
use std::time::Instant;
use tracing::{info, warn};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFActivate, IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFSample,
    IMFTransform, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFStartup, MFTEnumEx, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO, MFSTARTUP_NOSOCKET,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const ME_TRANSFORM_NEED_INPUT: u32 = 600;
const ME_TRANSFORM_HAVE_OUTPUT: u32 = 601;

pub struct MfVideoDecoder {
    transform: IMFTransform,
    is_async: bool,
    event_gen: Option<IMFMediaEventGenerator>,
    pending_need_input: usize,
    width: u32,
    height: u32,
    stride: u32,
    frame_idx: u64,
    started_at: Instant,
}

unsafe impl Send for MfVideoDecoder {}

impl MfVideoDecoder {
    pub fn new(codec: VideoCodec, prefer_hw_only: bool) -> anyhow::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup failed")?;

            let in_subtype = match codec {
                VideoCodec::H264 => MFVideoFormat_H264,
                VideoCodec::Hevc => MFVideoFormat_HEVC,
                VideoCodec::Av1 => return Err(anyhow!("AV1 MF decoder not supported here")),
            };

            let candidates = activate_decoder_candidates(&in_subtype, prefer_hw_only)?;
            let mut last_err = anyhow!("no Media Foundation {codec:?} decoder candidates found");

            for (transform, name, is_hardware, is_async) in candidates {
                match Self::configure_mft(transform, &name, is_hardware, is_async, &in_subtype) {
                    Ok(dec) => return Ok(dec),
                    Err(err) => {
                        warn!(decoder = %name, is_hardware, error = %err, "MF decoder candidate failed; trying next");
                        last_err = err;
                    }
                }
            }
            Err(last_err)
        }
    }

    unsafe fn configure_mft(
        transform: IMFTransform,
        name: &str,
        is_hardware: bool,
        is_async: bool,
        in_subtype: &GUID,
    ) -> anyhow::Result<Self> {
        if let Ok(attrs) = transform.GetAttributes() {
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            if is_async {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            }
        }

        let in_type = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, in_subtype)?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform
            .SetInputType(0, &in_type, 0)
            .context("MF decoder SetInputType failed")?;

        select_nv12_output_type(&transform).context("MF decoder SetOutputType(NV12) failed")?;

        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .context("MF decoder BEGIN_STREAMING failed")?;
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .context("MF decoder START_OF_STREAM failed")?;

        let event_gen = if is_async {
            Some(transform.cast::<IMFMediaEventGenerator>()?)
        } else {
            None
        };

        let (width, height, stride) = read_output_dimensions(&transform).unwrap_or((1920, 1080, 1920));
        info!(
            decoder = %name,
            is_hardware,
            is_async,
            width,
            height,
            "configured Media Foundation hardware/software video decoder"
        );

        Ok(Self {
            transform,
            is_async,
            event_gen,
            pending_need_input: 0,
            width,
            height,
            stride,
            frame_idx: 0,
            started_at: Instant::now(),
        })
    }

    pub fn decode_access_unit(&mut self, annex_b: &[u8]) -> anyhow::Result<Option<DecodedFrame>> {
        if annex_b.is_empty() {
            return Ok(None);
        }

        unsafe {
            let mut early_frame = None;
            if self.is_async {
                if let Some(gen) = self.event_gen.clone() {
                    while self.pending_need_input == 0 {
                        let ev = gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
                        let kind = ev.GetType()?;
                        if kind == ME_TRANSFORM_NEED_INPUT {
                            self.pending_need_input += 1;
                        } else if kind == ME_TRANSFORM_HAVE_OUTPUT {
                            if let Some(f) = self.drain_output()? {
                                early_frame = Some(f);
                            }
                        }
                    }
                    self.pending_need_input -= 1;
                }
            }

            let mem_buf = MFCreateMemoryBuffer(annex_b.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            mem_buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(annex_b.as_ptr(), ptr, annex_b.len());
            mem_buf.Unlock()?;
            mem_buf.SetCurrentLength(annex_b.len() as u32)?;

            let sample = MFCreateSample()?;
            sample.AddBuffer(&mem_buf)?;
            let ts_hns = (self.started_at.elapsed().as_nanos() / 100) as i64;
            let _ = sample.SetSampleTime(ts_hns);
            self.frame_idx += 1;

            self.transform
                .ProcessInput(0, &sample, 0)
                .context("MF decoder ProcessInput failed")?;

            if self.is_async {
                if let Some(gen) = self.event_gen.clone() {
                    for _ in 0..8 {
                        let ev = gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
                        let kind = ev.GetType()?;
                        if kind == ME_TRANSFORM_HAVE_OUTPUT {
                            if let Some(f) = self.drain_output()? {
                                return Ok(Some(f));
                            }
                        } else if kind == ME_TRANSFORM_NEED_INPUT {
                            self.pending_need_input += 1;
                            if early_frame.is_some() {
                                return Ok(early_frame);
                            }
                            return Ok(None);
                        }
                    }
                }
                return Ok(early_frame);
            }

            let drained = self.drain_output()?;
            Ok(drained.or(early_frame))
        }
    }

    unsafe fn drain_output(&mut self) -> anyhow::Result<Option<DecodedFrame>> {
        let mut latest = None;
        for _ in 0..4 {
            let out_info = self.transform.GetOutputStreamInfo(0)?;
            let alloc_sample = (out_info.dwFlags & 0x0000_0100) == 0;

            let mut output_sample: Option<IMFSample> = if alloc_sample {
                let s = MFCreateSample()?;
                let min_bytes = out_info.cbSize.max(self.width * self.height * 2);
                let buf = MFCreateMemoryBuffer(min_bytes)?;
                s.AddBuffer(&buf)?;
                Some(s)
            } else {
                None
            };

            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(output_sample.take()),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let res = self.transform.ProcessOutput(0, &mut buffers, &mut status);
            let returned_sample = std::mem::ManuallyDrop::take(&mut buffers[0].pSample);
            let _ = std::mem::ManuallyDrop::take(&mut buffers[0].pEvents);

            match res {
                Ok(()) => {
                    if let Some(sample) = returned_sample {
                        if let Some(frame) = self.extract_nv12(&sample)? {
                            latest = Some(frame);
                        }
                    }
                    if !self.is_async {
                        continue;
                    }
                    break;
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    select_nv12_output_type(&self.transform)?;
                    if let Ok((w, h, stride)) = read_output_dimensions(&self.transform) {
                        self.width = w;
                        self.height = h;
                        self.stride = stride;
                    }
                    continue;
                }
                Err(err) => return Err(err.into()),
            }
        }
        Ok(latest)
    }

    unsafe fn extract_nv12(&mut self, sample: &IMFSample) -> anyhow::Result<Option<DecodedFrame>> {
        if let Ok((w, h, stride)) = read_output_dimensions(&self.transform) {
            self.width = w;
            self.height = h;
            self.stride = stride;
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let uv_h = h.div_ceil(2);
        if w == 0 || h == 0 {
            return Ok(None);
        }

        let buf: IMFMediaBuffer = sample.ConvertToContiguousBuffer()?;
        let buf_len = buf.GetCurrentLength().unwrap_or(0) as usize;
        if let Ok(buf2d) = buf.cast::<IMF2DBuffer>() {
            let mut scanline0 = std::ptr::null_mut();
            let mut pitch = 0i32;
            if buf2d.Lock2D(&mut scanline0, &mut pitch).is_ok() {
                let stride = pitch.unsigned_abs() as usize;
                let y_len = stride * h;
                let uv_len = stride * uv_h;
                let res = if pitch > 0 && stride >= w && buf_len >= y_len + uv_len {
                    let slice = std::slice::from_raw_parts(scanline0, y_len + uv_len);
                    let y = slice[..y_len].to_vec();
                    let uv = slice[y_len..y_len + uv_len].to_vec();
                    Some(DecodedFrame {
                        width: w,
                        height: h,
                        pixels: DecodedPixels::Nv12 {
                            y,
                            uv,
                            y_stride: stride,
                            uv_stride: stride,
                        },
                    })
                } else {
                    None
                };
                let _ = buf2d.Unlock2D();
                if res.is_some() {
                    return Ok(res);
                }
            }
        }

        let mut ptr = std::ptr::null_mut();
        let mut cur_len = 0u32;
        buf.Lock(&mut ptr, None, Some(&mut cur_len))?;
        let stride = (self.stride as usize).max(w);
        let y_len = stride * h;
        let uv_len = stride * uv_h;
        let out = if cur_len as usize >= y_len + uv_len {
            let slice = std::slice::from_raw_parts(ptr, cur_len as usize);
            Some(DecodedFrame {
                width: w,
                height: h,
                pixels: DecodedPixels::Nv12 {
                    y: slice[..y_len].to_vec(),
                    uv: slice[y_len..y_len + uv_len].to_vec(),
                    y_stride: stride,
                    uv_stride: stride,
                },
            })
        } else {
            None
        };
        buf.Unlock()?;
        Ok(out)
    }
}

impl Drop for MfVideoDecoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        }
    }
}

unsafe fn activate_decoder_candidates(
    in_subtype: &GUID,
    prefer_hw_only: bool,
) -> anyhow::Result<Vec<(IMFTransform, String, bool, bool)>> {
    let in_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: *in_subtype,
    };
    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };

    let mut flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    if !prefer_hw_only {
        flags |= MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT;
    }

    let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    MFTEnumEx(
        MFT_CATEGORY_VIDEO_DECODER,
        flags,
        Some(&in_info),
        Some(&out_info),
        &mut activates_ptr,
        &mut count,
    )?;

    let mut result = Vec::new();
    if !activates_ptr.is_null() && count > 0 {
        let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
        for slot in slice.iter() {
            if let Some(act) = slot {
                let name = read_friendly_name(act);
                let is_hw = name.contains("NVIDIA")
                    || name.contains("AMD")
                    || name.contains("Intel")
                    || name.contains("Hardware")
                    || name.contains("DXVA");
                if let Ok(transform) = act.ActivateObject::<IMFTransform>() {
                    let is_async = transform
                        .GetAttributes()
                        .and_then(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC))
                        .unwrap_or(0)
                        != 0;
                    result.push((transform, name, is_hw, is_async));
                }
            }
        }
        for slot in slice.iter_mut() {
            let _ = slot.take();
        }
        CoTaskMemFree(Some(activates_ptr as *const _));
    }

    result.sort_by_key(|(_, _, is_hw, _)| std::cmp::Reverse(*is_hw));
    Ok(result)
}

unsafe fn select_nv12_output_type(transform: &IMFTransform) -> anyhow::Result<()> {
    for idx in 0..32 {
        let Ok(candidate) = transform.GetOutputAvailableType(0, idx) else {
            break;
        };
        if candidate.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
            transform.SetOutputType(0, &candidate, 0)?;
            return Ok(());
        }
    }
    let out_type = MFCreateMediaType()?;
    out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    transform.SetOutputType(0, &out_type, 0)?;
    Ok(())
}

unsafe fn read_output_dimensions(transform: &IMFTransform) -> anyhow::Result<(u32, u32, u32)> {
    let media_type: IMFMediaType = transform.GetOutputCurrentType(0)?;
    let size_u64 = media_type.GetUINT64(&MF_MT_FRAME_SIZE)?;
    let width = (size_u64 >> 32) as u32;
    let height = (size_u64 & 0xFFFF_FFFF) as u32;
    let stride = media_type
        .GetUINT32(&MF_MT_DEFAULT_STRIDE)
        .unwrap_or(width)
        .max(width);
    Ok((width, height, stride))
}

unsafe fn read_friendly_name(act: &IMFActivate) -> String {
    let mut ptr = PWSTR::null();
    let mut len = 0u32;
    if act
        .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut ptr, &mut len)
        .is_ok()
        && !ptr.is_null()
    {
        let s = ptr.to_string().unwrap_or_else(|_| "MF Decoder".into());
        CoTaskMemFree(Some(ptr.0 as *const _));
        s
    } else {
        "MF Decoder".into()
    }
}
