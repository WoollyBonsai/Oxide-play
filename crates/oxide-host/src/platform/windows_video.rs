//! Windows 11/10 DXGI Desktop Duplication + Media Foundation H.264/HEVC hardware/software encoder.

use super::{compute_scaled_dimensions, EncodedFrame, VideoCapturer};
use anyhow::{anyhow, Context};
use oxide_protocol::VideoCodec;
use std::time::Instant;
use tracing::{debug, info, warn};
use windows::core::{Interface, GUID, PWSTR, VARIANT};
use windows::Win32::Foundation::{BOOL, HMODULE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Resource,
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_VIDEO_ENCODER, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Media::MediaFoundation::{
    eAVEncH265VProfile_Main_420_8, CODECAPI_AVEncCommonMeanBitRate, ICodecAPI, IMFActivate,
    IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator, IMFSample, IMFTransform,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFStartup, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO,
    MFSTARTUP_NOSOCKET, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_LOW_LATENCY, MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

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

/// GPU D3D11 VideoProcessor pipeline converting BGRA desktop frames directly to NV12 textures.
struct GpuColorConverter {
    video_context: ID3D11VideoContext,
    video_processor: ID3D11VideoProcessor,
    bgra_tex: ID3D11Texture2D,
    nv12_tex: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,
    output_view: ID3D11VideoProcessorOutputView,
}

impl GpuColorConverter {
    unsafe fn new(
        device: &ID3D11Device,
        in_width: u32,
        in_height: u32,
        out_width: u32,
        out_height: u32,
        fps: u32,
    ) -> anyhow::Result<Self> {
        let video_device: ID3D11VideoDevice = device.cast()?;
        let imm_ctx = device.GetImmediateContext()?;
        let video_context: ID3D11VideoContext = imm_ctx.cast()?;

        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: fps.max(1),
                Denominator: 1,
            },
            InputWidth: in_width,
            InputHeight: in_height,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: fps.max(1),
                Denominator: 1,
            },
            OutputWidth: out_width,
            OutputHeight: out_height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator: ID3D11VideoProcessorEnumerator =
            video_device.CreateVideoProcessorEnumerator(&content_desc)?;
        let video_processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

        let bgra_desc = D3D11_TEXTURE2D_DESC {
            Width: in_width,
            Height: in_height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut bgra_tex = None;
        device.CreateTexture2D(&bgra_desc, None, Some(&mut bgra_tex))?;
        let bgra_tex = bgra_tex.ok_or_else(|| anyhow!("CreateTexture2D BGRA failed"))?;

        let mut nv12_desc = D3D11_TEXTURE2D_DESC {
            Width: out_width,
            Height: out_height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0
                | D3D11_BIND_SHADER_RESOURCE.0
                | D3D11_BIND_VIDEO_ENCODER.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut nv12_tex = None;
        if device
            .CreateTexture2D(&nv12_desc, None, Some(&mut nv12_tex))
            .is_err()
        {
            nv12_desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
            device.CreateTexture2D(&nv12_desc, None, Some(&mut nv12_tex))?;
        }
        let nv12_tex = nv12_tex.ok_or_else(|| anyhow!("CreateTexture2D NV12 failed"))?;

        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut input_view = None;
        let bgra_res: ID3D11Resource = bgra_tex.cast()?;
        video_device.CreateVideoProcessorInputView(
            &bgra_res,
            &enumerator,
            &in_desc,
            Some(&mut input_view),
        )?;
        let input_view =
            input_view.ok_or_else(|| anyhow!("CreateVideoProcessorInputView failed"))?;

        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut output_view = None;
        let nv12_res: ID3D11Resource = nv12_tex.cast()?;
        video_device.CreateVideoProcessorOutputView(
            &nv12_res,
            &enumerator,
            &out_desc,
            Some(&mut output_view),
        )?;
        let output_view =
            output_view.ok_or_else(|| anyhow!("CreateVideoProcessorOutputView failed"))?;

        Ok(Self {
            video_context,
            video_processor,
            bgra_tex,
            nv12_tex,
            input_view,
            output_view,
        })
    }

    unsafe fn convert(
        &self,
        context: &ID3D11DeviceContext,
        src_bgra: &ID3D11Texture2D,
    ) -> anyhow::Result<&ID3D11Texture2D> {
        context.CopyResource(&self.bgra_tex, src_bgra);
        let stream = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: BOOL(1),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(self.input_view.clone())),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: std::mem::ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        }];
        let res = self
            .video_context
            .VideoProcessorBlt(&self.video_processor, &self.output_view, 0, &stream);
        let _ = std::mem::ManuallyDrop::into_inner(std::ptr::read(&stream[0].pInputSurface));
        res?;
        Ok(&self.nv12_tex)
    }
}

/// Captures the Windows desktop via DXGI Desktop Duplication and encodes H.264/HEVC via Media Foundation.
pub struct DxgiMfCapturer {
    display_idx: u32,
    codec: VideoCodec,
    capture_w: u32,
    capture_h: u32,
    req_w: u32,
    req_h: u32,
    width: u32,
    height: u32,
    target_fps: u32,
    bitrate_kbps: u32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: Option<IDXGIOutputDuplication>,
    gpu_converter: Option<GpuColorConverter>,
    staging: ID3D11Texture2D,
    nv12_buf: Vec<u8>,
    has_cached_frame: bool,
    encoder: MfVideoEncoder,
    started_at: Instant,
    frame_idx: u64,
    force_idr: bool,
    logged_first_frame: bool,
    capture_thread_com_init: bool,
}

// D3D11/MF COM interfaces used exclusively from the dedicated capture thread.
unsafe impl Send for DxgiMfCapturer {}

impl DxgiMfCapturer {
    pub fn new(
        display_idx: u32,
        preferred_width: u32,
        preferred_height: u32,
        target_fps: u32,
        bitrate_kbps: u32,
        codec: VideoCodec,
    ) -> anyhow::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup failed")?;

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
            if let Ok(mt) = context.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(BOOL(1));
            }

            let (duplication, capture_w, capture_h) = create_duplication(&device, display_idx)?;
            let staging = create_staging_texture(&device, capture_w, capture_h)?;
            let (width, height) =
                compute_scaled_dimensions(capture_w, capture_h, preferred_width, preferred_height);

            let gpu_converter = match GpuColorConverter::new(
                &device,
                capture_w,
                capture_h,
                width,
                height,
                target_fps,
            ) {
                Ok(conv) => {
                    info!(
                        capture_w,
                        capture_h,
                        encode_w = width,
                        encode_h = height,
                        "D3D11 VideoProcessor GPU BGRA->NV12 ready"
                    );
                    Some(conv)
                }
                Err(err) => {
                    warn!(error = %err, "D3D11 VideoProcessor unavailable; falling back to CPU BGRA->NV12");
                    None
                }
            };

            let encoder = MfVideoEncoder::new_with_fallback(
                &device,
                codec,
                width,
                height,
                target_fps,
                bitrate_kbps,
                true,
                gpu_converter.is_some(),
            )?;

            info!(
                display_idx,
                ?codec,
                capture_w,
                capture_h,
                width,
                height,
                target_fps,
                bitrate_kbps,
                gpu_zero_copy = encoder.uses_d3d_surfaces && gpu_converter.is_some(),
                "DXGI + Media Foundation video pipeline ready"
            );

            Ok(Self {
                display_idx,
                codec,
                capture_w,
                capture_h,
                req_w: preferred_width,
                req_h: preferred_height,
                width,
                height,
                target_fps: target_fps.max(1),
                bitrate_kbps,
                device,
                context,
                duplication: Some(duplication),
                gpu_converter,
                staging,
                nv12_buf: vec![0u8; (width as usize * height as usize * 3) / 2],
                has_cached_frame: false,
                encoder,
                started_at: Instant::now(),
                frame_idx: 0,
                force_idr: true,
                logged_first_frame: false,
                capture_thread_com_init: false,
            })
        }
    }

    fn recreate_duplication(&mut self) -> anyhow::Result<()> {
        self.duplication = None;
        let (dupl, cap_w, cap_h) = unsafe { create_duplication(&self.device, self.display_idx)? };
        let (enc_w, enc_h) = compute_scaled_dimensions(cap_w, cap_h, self.req_w, self.req_h);
        if cap_w != self.capture_w || cap_h != self.capture_h {
            self.capture_w = cap_w;
            self.capture_h = cap_h;
            self.staging = unsafe { create_staging_texture(&self.device, cap_w, cap_h)? };
        }
        if enc_w != self.width || enc_h != self.height {
            self.width = enc_w;
            self.height = enc_h;
            self.nv12_buf.resize((enc_w as usize * enc_h as usize * 3) / 2, 0);
            self.gpu_converter = unsafe {
                GpuColorConverter::new(&self.device, cap_w, cap_h, enc_w, enc_h, self.target_fps)
                    .ok()
            };
            self.encoder = unsafe {
                MfVideoEncoder::new_with_fallback(
                    &self.device,
                    self.codec,
                    enc_w,
                    enc_h,
                    self.target_fps,
                    self.bitrate_kbps,
                    true,
                    self.gpu_converter.is_some(),
                )?
            };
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

    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) {
        let clamped = bitrate_kbps.clamp(1_000, 150_000);
        if self.bitrate_kbps != clamped {
            self.bitrate_kbps = clamped;
            self.encoder.set_bitrate_kbps(clamped);
        }
    }

    fn reconfigure(
        &mut self,
        req_w: u32,
        req_h: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> anyhow::Result<()> {
        self.req_w = req_w;
        self.req_h = req_h;
        if fps > 0 {
            self.target_fps = fps.clamp(15, 240);
        }
        if bitrate_kbps > 0 {
            self.bitrate_kbps = bitrate_kbps.clamp(1_000, 150_000);
        }

        let (enc_w, enc_h) =
            compute_scaled_dimensions(self.capture_w, self.capture_h, self.req_w, self.req_h);
        if enc_w != self.width || enc_h != self.height {
            self.width = enc_w;
            self.height = enc_h;
            self.nv12_buf.resize((enc_w as usize * enc_h as usize * 3) / 2, 0);
            self.gpu_converter = unsafe {
                GpuColorConverter::new(
                    &self.device,
                    self.capture_w,
                    self.capture_h,
                    enc_w,
                    enc_h,
                    self.target_fps,
                )
                .ok()
            };
            self.encoder = unsafe {
                MfVideoEncoder::new_with_fallback(
                    &self.device,
                    self.codec,
                    enc_w,
                    enc_h,
                    self.target_fps,
                    self.bitrate_kbps,
                    true,
                    self.gpu_converter.is_some(),
                )?
            };
            self.has_cached_frame = false;
            self.force_idr = true;
            info!(enc_w, enc_h, fps = self.target_fps, bitrate = self.bitrate_kbps, "reconfigured stream resolution");
        } else {
            self.encoder.set_bitrate_kbps(self.bitrate_kbps);
            self.force_idr = true;
        }
        Ok(())
    }

    fn next_frame(&mut self, timeout_ms: u32) -> anyhow::Result<Option<EncodedFrame>> {
        if !self.capture_thread_com_init {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            self.capture_thread_com_init = true;
        }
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
                // Desktop had no pixel changes; re-emit cached frame if client requested an IDR
                // or keep a steady stream alive for smooth decoder pacing.
                if self.has_cached_frame && self.force_idr {
                    self.force_idr = false;
                    let timestamp_hns =
                        (self.frame_idx as i64) * (10_000_000 / self.target_fps as i64);
                    let frame_dur_hns = 10_000_000 / self.target_fps as i64;
                    self.frame_idx += 1;
                    if let Some((data, is_keyframe)) = self.encoder.encode_nv12_bytes(
                        &self.nv12_buf,
                        timestamp_hns,
                        frame_dur_hns,
                        true,
                    )? {
                        return Ok(Some(EncodedFrame {
                            is_keyframe,
                            timestamp_us: self.started_at.elapsed().as_micros() as u64,
                            data,
                        }));
                    }
                }
                return Ok(None);
            }
            Err(err) if err.code() == DXGI_ERROR_ACCESS_LOST => {
                warn!("DXGI_ERROR_ACCESS_LOST (UAC / fullscreen switch); recreating duplication");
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
            let timestamp_hns = (self.frame_idx as i64) * (10_000_000 / self.target_fps as i64);
            let frame_dur_hns = 10_000_000 / self.target_fps as i64;
            let force_kf = self.force_idr;
            self.force_idr = false;
            self.frame_idx += 1;

            let encoded = if self.encoder.uses_d3d_surfaces {
                if let Some(conv) = &self.gpu_converter {
                    let nv12_tex = unsafe { conv.convert(&self.context, &tex)? };
                    match self.encoder.encode_d3d_surface(
                        nv12_tex,
                        timestamp_hns,
                        frame_dur_hns,
                        force_kf,
                    ) {
                        Ok(out) => out,
                        Err(err) if !self.logged_first_frame => {
                            warn!(error = %err, "D3D11 surface encode failed; switching to CPU NV12 encoder fallback");
                            self.encoder = unsafe {
                                MfVideoEncoder::new_with_fallback(
                                    &self.device,
                                    self.codec,
                                    self.width,
                                    self.height,
                                    self.target_fps,
                                    self.bitrate_kbps,
                                    true,
                                    false,
                                )?
                            };
                            self.force_idr = true;
                            match self.encode_cpu_copy(&tex, timestamp_hns, frame_dur_hns, true) {
                                Ok(out) => out,
                                Err(hw_cpu_err) if self.encoder.is_hardware => {
                                    warn!(error = %hw_cpu_err, "Hardware MFT CPU NV12 encode failed; falling back to software MFT");
                                    self.encoder = unsafe {
                                        MfVideoEncoder::new_with_fallback(
                                            &self.device,
                                            self.codec,
                                            self.width,
                                            self.height,
                                            self.target_fps,
                                            self.bitrate_kbps,
                                            false,
                                            false,
                                        )?
                                    };
                                    self.force_idr = true;
                                    self.encoder.encode_nv12_bytes(
                                        &self.nv12_buf,
                                        timestamp_hns,
                                        frame_dur_hns,
                                        true,
                                    )?
                                }
                                Err(err) => return Err(err),
                            }
                        }
                        Err(err) => return Err(err),
                    }
                } else {
                    self.encode_cpu_with_sw_fallback(&tex, timestamp_hns, frame_dur_hns, force_kf)?
                }
            } else {
                self.encode_cpu_with_sw_fallback(&tex, timestamp_hns, frame_dur_hns, force_kf)?
            };

            if let Some((data, is_keyframe)) = encoded {
                self.has_cached_frame = true;
                if !self.logged_first_frame {
                    self.logged_first_frame = true;
                    info!(
                        bytes = data.len(),
                        is_keyframe,
                        "encoded first live desktop H.264 frame"
                    );
                }
                Ok(Some(EncodedFrame {
                    is_keyframe,
                    timestamp_us: self.started_at.elapsed().as_micros() as u64,
                    data,
                }))
            } else {
                Ok(None)
            }
        })();

        unsafe {
            let _ = dupl.ReleaseFrame();
        }
        process_res
    }
}

impl DxgiMfCapturer {
    fn encode_cpu_with_sw_fallback(
        &mut self,
        tex: &ID3D11Texture2D,
        timestamp_hns: i64,
        frame_dur_hns: i64,
        force_kf: bool,
    ) -> anyhow::Result<Option<(Vec<u8>, bool)>> {
        match self.encode_cpu_copy(tex, timestamp_hns, frame_dur_hns, force_kf) {
            Ok(out) => Ok(out),
            Err(err) if !self.logged_first_frame && self.encoder.is_hardware => {
                warn!(error = %err, "Hardware MFT encode failed; falling back to software MFT");
                self.encoder = unsafe {
                    MfVideoEncoder::new_with_fallback(
                        &self.device,
                        self.codec,
                        self.width,
                        self.height,
                        self.target_fps,
                        self.bitrate_kbps,
                        false,
                        false,
                    )?
                };
                self.force_idr = true;
                self.encoder
                    .encode_nv12_bytes(&self.nv12_buf, timestamp_hns, frame_dur_hns, true)
                    .map(|res| {
                        self.has_cached_frame = true;
                        res
                    })
            }
            Err(err) => Err(err),
        }
    }

    fn encode_cpu_copy(
        &mut self,
        tex: &ID3D11Texture2D,
        timestamp_hns: i64,
        frame_dur_hns: i64,
        force_kf: bool,
    ) -> anyhow::Result<Option<(Vec<u8>, bool)>> {
        unsafe {
            self.context.CopyResource(&self.staging, tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let slice = std::slice::from_raw_parts(
                mapped.pData as *const u8,
                mapped.RowPitch as usize * self.capture_h as usize,
            );
            bgra_to_nv12_scaled(
                slice,
                mapped.RowPitch as usize,
                self.capture_w as usize,
                self.capture_h as usize,
                self.width as usize,
                self.height as usize,
                &mut self.nv12_buf,
            );
            self.context.Unmap(&self.staging, 0);
        }
        self.encoder
            .encode_nv12_bytes(&self.nv12_buf, timestamp_hns, frame_dur_hns, force_kf)
            .map(|res| {
                self.has_cached_frame = true;
                res
            })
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

struct MfVideoEncoder {
    transform: IMFTransform,
    is_hardware: bool,
    is_async: bool,
    uses_d3d_surfaces: bool,
    pending_need_input: usize,
    event_gen: Option<IMFMediaEventGenerator>,
    _dxgi_mgr: Option<IMFDXGIDeviceManager>,
}

impl MfVideoEncoder {
    #[allow(clippy::too_many_arguments)]
    unsafe fn new_with_fallback(
        device: &ID3D11Device,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        allow_hardware: bool,
        allow_d3d_surfaces: bool,
    ) -> anyhow::Result<Self> {
        let candidates = activate_encoder_candidates(codec)?;
        let mut last_err = anyhow!("no Media Foundation {codec:?} encoder candidates found");

        for (transform, name, is_hardware, is_async) in candidates {
            if is_hardware && !allow_hardware {
                continue;
            }
            let try_d3d = is_hardware && allow_d3d_surfaces;
            match Self::configure_mft(
                transform,
                &name,
                codec,
                is_hardware,
                is_async,
                try_d3d,
                device,
                width,
                height,
                fps,
                bitrate_kbps,
            ) {
                Ok(enc) => return Ok(enc),
                Err(err) => {
                    warn!(encoder = %name, ?codec, is_hardware, error = %err, "encoder candidate failed setup; trying next MFT");
                    last_err = err;
                }
            }
        }

        Err(last_err)
    }

    fn set_bitrate_kbps(&self, bitrate_kbps: u32) {
        unsafe {
            if let Ok(codec_api) = self.transform.cast::<ICodecAPI>() {
                let bps = bitrate_kbps.saturating_mul(1000);
                if codec_api
                    .SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bps))
                    .is_ok()
                {
                    info!(bitrate_kbps, "dynamically updated encoder bitrate");
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn configure_mft(
        transform: IMFTransform,
        name: &str,
        codec: VideoCodec,
        is_hardware: bool,
        is_async: bool,
        try_d3d: bool,
        device: &ID3D11Device,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> anyhow::Result<Self> {
        if let Ok(attrs) = transform.GetAttributes() {
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            if is_async {
                attrs
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .context("MF_TRANSFORM_ASYNC_UNLOCK failed")?;
            }
        }

        if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
            let _ = codec_api.SetValue(&CODECAPI_RATE_CONTROL_MODE, &VARIANT::from(0u32));
            let _ = codec_api.SetValue(&CODECAPI_B_PICTURE_COUNT, &VARIANT::from(0u32));
            let _ = codec_api.SetValue(
                &CODECAPI_AVEncCommonMeanBitRate,
                &VARIANT::from(bitrate_kbps.saturating_mul(1000)),
            );
        }

        let mut dxgi_mgr_opt = None;
        let mut uses_d3d_surfaces = false;
        if try_d3d {
            let mut reset_token = 0u32;
            let mut dxgi_mgr = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_mgr)?;
            if let Some(mgr) = dxgi_mgr {
                mgr.ResetDevice(device, reset_token)?;
                // Media Foundation expects the raw COM interface pointer as `ulParam`, NOT `&mgr`!
                if transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)
                    .is_ok()
                {
                    uses_d3d_surfaces = true;
                    dxgi_mgr_opt = Some(mgr);
                }
            }
        }

        let (out_subtype, out_profile) = match codec {
            VideoCodec::H264 => (MFVideoFormat_H264, H264_PROFILE_MAIN),
            VideoCodec::Hevc => (MFVideoFormat_HEVC, eAVEncH265VProfile_Main_420_8.0 as u32),
            VideoCodec::Av1 => anyhow::bail!("AV1 encode not implemented yet"),
        };

        let out_type = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &out_subtype)?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))?;
        out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out_type.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, out_profile)?;
        transform
            .SetOutputType(0, &out_type, 0)
            .with_context(|| format!("SetOutputType({codec:?}) failed"))?;

        let in_type = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))?;
        in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
        in_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, width)?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform
            .SetInputType(0, &in_type, 0)
            .context("SetInputType(NV12) failed")?;

        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .context("BEGIN_STREAMING failed")?;
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .context("START_OF_STREAM failed")?;

        let event_gen = if is_async {
            Some(transform.cast::<IMFMediaEventGenerator>()?)
        } else {
            None
        };

        info!(
            encoder = %name,
            is_hardware,
            is_async,
            uses_d3d_surfaces,
            "configured Media Foundation H.264 encoder"
        );

        Ok(Self {
            transform,
            is_hardware,
            is_async,
            uses_d3d_surfaces,
            pending_need_input: 0,
            event_gen,
            _dxgi_mgr: dxgi_mgr_opt,
        })
    }

    fn encode_d3d_surface(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        timestamp_hns: i64,
        duration_hns: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Option<(Vec<u8>, bool)>> {
        unsafe {
            let mem_buf = MFCreateDXGISurfaceBuffer(
                &ID3D11Texture2D::IID,
                nv12_tex,
                0,
                BOOL(0),
            )?;
            if let Ok(buf2d) = mem_buf.cast::<windows::Win32::Media::MediaFoundation::IMF2DBuffer>()
            {
                if let Ok(len) = buf2d.GetContiguousLength() {
                    let _ = mem_buf.SetCurrentLength(len);
                }
            }
            self.submit_sample_buffer(mem_buf, timestamp_hns, duration_hns, force_keyframe)
        }
    }

    fn encode_nv12_bytes(
        &mut self,
        nv12: &[u8],
        timestamp_hns: i64,
        duration_hns: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Option<(Vec<u8>, bool)>> {
        unsafe {
            let mem_buf: IMFMediaBuffer = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            mem_buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
            mem_buf.Unlock()?;
            mem_buf.SetCurrentLength(nv12.len() as u32)?;
            self.submit_sample_buffer(mem_buf, timestamp_hns, duration_hns, force_keyframe)
        }
    }

    unsafe fn submit_sample_buffer(
        &mut self,
        mem_buf: IMFMediaBuffer,
        timestamp_hns: i64,
        duration_hns: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Option<(Vec<u8>, bool)>> {
        if force_keyframe {
            if let Ok(codec_api) = self.transform.cast::<ICodecAPI>() {
                let _ = codec_api.SetValue(&CODECAPI_FORCE_KEYFRAME, &VARIANT::from(1u32));
            }
        }

        let mut buffered_output = None;
        if self.is_async {
            if let Some(gen) = self.event_gen.clone() {
                while self.pending_need_input == 0 {
                    let ev = gen
                        .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                        .context("MF GetEvent(pre-input) failed")?;
                    let kind = ev.GetType().context("MF Event GetType failed")?;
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
        sample.AddBuffer(&mem_buf)?;
        sample.SetSampleTime(timestamp_hns)?;
        sample.SetSampleDuration(duration_hns)?;

        self.transform
            .ProcessInput(0, &sample, 0)
            .context("MF ProcessInput failed")?;

        if self.is_async {
            if let Some(gen) = self.event_gen.clone() {
                loop {
                    let ev = gen
                        .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                        .context("MF GetEvent(post-input) failed")?;
                    let kind = ev.GetType().context("MF Event GetType failed")?;
                    if kind == ME_TRANSFORM_HAVE_OUTPUT {
                        return self.drain_output();
                    }
                    if kind == ME_TRANSFORM_NEED_INPUT {
                        self.pending_need_input += 1;
                        return Ok(buffered_output);
                    }
                }
            }
        }

        self.drain_output()
    }

    unsafe fn drain_output(&self) -> anyhow::Result<Option<(Vec<u8>, bool)>> {
        for attempt in 0..2 {
            let out_info = self
                .transform
                .GetOutputStreamInfo(0)
                .context("MF GetOutputStreamInfo failed")?;
            let alloc_sample = (out_info.dwFlags & 0x0000_0100) == 0;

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

            let sample_opt =
                std::mem::ManuallyDrop::into_inner(std::ptr::read(&out_buffers[0].pSample));
            let _events_opt =
                std::mem::ManuallyDrop::into_inner(std::ptr::read(&out_buffers[0].pEvents));

            match res {
                Ok(()) => {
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
                    return Ok(Some((data, is_keyframe)));
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE && attempt == 0 => {
                    debug!("MF_E_TRANSFORM_STREAM_CHANGE; updating output media type");
                    if let Ok(new_out) = self.transform.GetOutputAvailableType(0, 0) {
                        let _ = self.transform.SetOutputType(0, &new_out, 0);
                    }
                    continue;
                }
                Err(err) => {
                    return Err(anyhow::Error::from(err)).context("MF ProcessOutput failed");
                }
            }
        }
        Ok(None)
    }
}

impl Drop for MfVideoEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

unsafe fn activate_encoder_candidates(
    codec: VideoCodec,
) -> anyhow::Result<Vec<(IMFTransform, String, bool, bool)>> {
    let out_subtype = match codec {
        VideoCodec::H264 => MFVideoFormat_H264,
        VideoCodec::Hevc => MFVideoFormat_HEVC,
        VideoCodec::Av1 => anyhow::bail!("AV1 encode not implemented yet"),
    };
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: out_subtype,
    };

    let mut result = Vec::new();
    for (flags, is_hardware) in [
        (
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            true,
        ),
        (
            MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_ASYNCMFT
                | MFT_ENUM_FLAG_LOCALMFT
                | MFT_ENUM_FLAG_SORTANDFILTER,
            false,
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
            for i in 0..count as usize {
                let item = std::ptr::read(activates.add(i));
                if let Some(act) = item {
                    let is_async = act
                        .GetUINT32(&MF_TRANSFORM_ASYNC)
                        .map(|v| v != 0)
                        .unwrap_or(false);
                    let mut name_ptr = PWSTR::null();
                    let mut name_len = 0u32;
                    let name = if act
                        .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name_ptr, &mut name_len)
                        .is_ok()
                    {
                        let s = name_ptr.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(name_ptr.0 as _));
                        s
                    } else {
                        "unknown-mft".into()
                    };
                    if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                        result.push((mft, name, is_hardware, is_async));
                    }
                }
            }
            CoTaskMemFree(Some(activates as _));
        }
    }

    if result.is_empty() {
        return Err(anyhow!("no Media Foundation H.264 encoder MFT found"));
    }
    Ok(result)
}

#[inline]
fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

/// Fast BT.601 BGRA-to-NV12 conversion with optional CPU nearest downscaling.
fn bgra_to_nv12_scaled(
    bgra: &[u8],
    stride: usize,
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    out_nv12: &mut [u8],
) {
    let y_len = dst_w * dst_h;
    let (y_plane, uv_plane) = out_nv12.split_at_mut(y_len);

    for dy in 0..dst_h {
        let sy = (dy * src_h) / dst_h;
        let row = &bgra[sy * stride..sy * stride + src_w * 4];
        let y_row = &mut y_plane[dy * dst_w..(dy + 1) * dst_w];
        for dx in 0..dst_w {
            let sx = (dx * src_w) / dst_w;
            let b = row[sx * 4] as i32;
            let g = row[sx * 4 + 1] as i32;
            let r = row[sx * 4 + 2] as i32;
            y_row[dx] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
        }

        if dy % 2 == 0 && (dy + 1) < dst_h {
            let uv_row = &mut uv_plane[(dy / 2) * dst_w..(dy / 2 + 1) * dst_w];
            for dx in (0..dst_w).step_by(2) {
                let sx = (dx * src_w) / dst_w;
                let b = row[sx * 4] as i32;
                let g = row[sx * 4 + 1] as i32;
                let r = row[sx * 4 + 2] as i32;
                let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                uv_row[dx] = u;
                if dx + 1 < dst_w {
                    uv_row[dx + 1] = v;
                }
            }
        }
    }
}
