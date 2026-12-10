//! Real-time system audio FFT spectrum, oscilloscope waveform, and MPRIS Now-Playing
//! metadata engine for Rowser's Winamp-Cyberpunk visualizer.
//!
//! On Linux (PipeWire / PulseAudio), captures live desktop audio from `@DEFAULT_MONITOR@`
//! via `parec` (automatically tracking Spotify, YouTube, X, or whichever output sink is
//! active) and queries MPRIS D-Bus players via `busctl` for live `Artist — Track` display.
//!
//! On macOS 14.2+, captures a mono mixdown of all system audio with a private Core Audio
//! process tap (requires the user's "System Audio Recording" permission).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const BAND_COUNT: usize = 24;
pub const WAVE_COUNT: usize = 32;

/// Snapshot of the live audio spectrum, waveform, and Now-Playing track metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSnapshot {
    /// 24 logarithmically spaced frequency bands (~40 Hz .. ~15.5 kHz), quantized 0..=255.
    pub bands: [u8; BAND_COUNT],
    /// 32 zero-crossing-aligned oscilloscope samples, quantized -127..=127.
    pub wave: [i8; WAVE_COUNT],
    /// True while audible signal is present (with a short release hold).
    pub active: bool,
    /// Human-readable source badge (e.g. `"SPOTIFY"`, `"YOUTUBE"`, `"ROWSER"`, `"LIVE"`).
    pub source: String,
    /// Current track string (e.g. `"Artist — Title"`), empty if unavailable.
    pub track: String,
}

impl Default for AudioSnapshot {
    fn default() -> Self {
        Self {
            bands: [0; BAND_COUNT],
            wave: [0; WAVE_COUNT],
            active: false,
            source: String::new(),
            track: String::new(),
        }
    }
}

#[derive(Default)]
struct SharedAudioState {
    bands: [u8; BAND_COUNT],
    wave: [i8; WAVE_COUNT],
    active: bool,
    source: String,
    track: String,
    mpris_playing: bool,
}

pub struct AudioVisualizerEngine {
    state: Arc<Mutex<SharedAudioState>>,
    stop: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    child_pid: Arc<std::sync::atomic::AtomicU32>,
}

impl AudioVisualizerEngine {
    pub fn start() -> Arc<Self> {
        let state = Arc::new(Mutex::new(SharedAudioState::default()));
        let stop = Arc::new(AtomicBool::new(false));

        #[cfg(target_os = "linux")]
        let child_pid = Arc::new(std::sync::atomic::AtomicU32::new(0));

        let engine = Arc::new(Self {
            state: state.clone(),
            stop: stop.clone(),
            #[cfg(target_os = "linux")]
            child_pid: child_pid.clone(),
        });

        #[cfg(target_os = "macos")]
        {
            let st_audio = state.clone();
            let stop_audio = stop.clone();
            let _ = std::thread::Builder::new()
                .name("rowser-audio-fft".to_string())
                .spawn(move || macos_tap::audio_fft_loop(st_audio, stop_audio));
        }

        #[cfg(target_os = "linux")]
        {
            let st_audio = state.clone();
            let stop_audio = stop.clone();
            let pid_audio = child_pid.clone();
            let _ = std::thread::Builder::new()
                .name("rowser-audio-fft".to_string())
                .spawn(move || linux_audio_fft_loop(st_audio, stop_audio, pid_audio));

            let st_mpris = state;
            let stop_mpris = stop;
            let _ = std::thread::Builder::new()
                .name("rowser-mpris".to_string())
                .spawn(move || linux_mpris_loop(st_mpris, stop_mpris));
        }

        engine
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        #[cfg(target_os = "linux")]
        {
            let pid = self.child_pid.swap(0, Ordering::AcqRel);
            if pid != 0 {
                // Terminate parec promptly so its blocking stdout read unblocks immediately.
                let _ = std::process::Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }

    pub fn snapshot(&self) -> AudioSnapshot {
        let st = self.state.lock().expect("audio state lock poisoned");
        let source = if !st.source.is_empty() && (st.mpris_playing || st.active) {
            st.source.clone()
        } else if st.active {
            "LIVE".to_string()
        } else {
            String::new()
        };
        let track = if st.mpris_playing || st.active {
            st.track.clone()
        } else {
            String::new()
        };
        AudioSnapshot {
            bands: st.bands,
            wave: st.wave,
            active: st.active,
            source,
            track,
        }
    }
}

impl Drop for AudioVisualizerEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

// ============================================================================
// Pure-Rust Radix-2 FFT + Perceptual Band Binning + Zero-Crossing Oscilloscope
// ============================================================================

#[cfg(any(target_os = "linux", test))]
const SAMPLE_RATE: f32 = 44_100.0;
const FFT_SIZE: usize = 1024;
const HOP_SIZE: usize = 512;

/// Precomputed Hann window and logarithmic frequency band bin ranges.
struct FftAnalyzer {
    hann: [f32; FFT_SIZE],
    band_ranges: [(usize, usize); BAND_COUNT],
    band_tilt: [f32; BAND_COUNT],
    smooth_bands: [f32; BAND_COUNT],
    agc_peak: f32,
    hold_frames: u32,
    re: [f32; FFT_SIZE],
    im: [f32; FFT_SIZE],
}

impl FftAnalyzer {
    #[cfg(any(target_os = "linux", test))]
    fn new() -> Self {
        Self::with_sample_rate(SAMPLE_RATE)
    }

    fn with_sample_rate(sample_rate: f32) -> Self {
        let mut hann = [0.0f32; FFT_SIZE];
        let denom = (FFT_SIZE - 1) as f32;
        for (i, w) in hann.iter_mut().enumerate() {
            *w = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * (i as f32) / denom).cos());
        }

        // Logarithmically spaced bands from 42 Hz to 15,500 Hz (Winamp / CAVA curve).
        let f_min: f32 = 42.0;
        let f_max: f32 = 15_500.0;
        let nyquist_bins = FFT_SIZE / 2;
        let hz_per_bin = sample_rate / (FFT_SIZE as f32);

        let mut band_ranges = [(1usize, 2usize); BAND_COUNT];
        let mut band_tilt = [1.0f32; BAND_COUNT];
        let mut prev_hi = 1usize;

        for b in 0..BAND_COUNT {
            let t0 = (b as f32) / (BAND_COUNT as f32);
            let t1 = ((b + 1) as f32) / (BAND_COUNT as f32);
            let f0 = f_min * (f_max / f_min).powf(t0);
            let f1 = f_min * (f_max / f_min).powf(t1);

            let mut lo = (f0 / hz_per_bin).floor() as usize;
            let mut hi = (f1 / hz_per_bin).ceil() as usize;
            lo = lo.max(prev_hi).min(nyquist_bins - 1);
            hi = hi.max(lo + 1).min(nyquist_bins);
            prev_hi = hi.min(nyquist_bins - 1);

            band_ranges[b] = (lo, hi);
            // Gentle perceptual tilt (+dB for mids/highs so cymbals & vocals sparkle).
            band_tilt[b] = 0.85 + 1.35 * t0.powf(0.85);
        }

        Self {
            hann,
            band_ranges,
            band_tilt,
            smooth_bands: [0.0; BAND_COUNT],
            agc_peak: 0.25,
            hold_frames: 0,
            re: [0.0; FFT_SIZE],
            im: [0.0; FFT_SIZE],
        }
    }

    /// Processes a 1024-sample mono float32 frame and outputs quantized bands, wave, and active flag.
    fn process(&mut self, samples: &[f32; FFT_SIZE]) -> ([u8; BAND_COUNT], [i8; WAVE_COUNT], bool) {
        // 1. Compute RMS energy to gate silence cleanly.
        let mut sum_sq = 0.0f32;
        for &s in samples.iter() {
            sum_sq += s * s;
        }
        let rms = (sum_sq / (FFT_SIZE as f32)).sqrt();
        // ~ -62 dBFS noise gate
        if rms > 0.0008 {
            self.hold_frames = 90; // ~1.05s at 86 hops/sec
        } else if self.hold_frames > 0 {
            self.hold_frames -= 1;
        }
        let active = self.hold_frames > 0;

        // 2. Apply Hann window & run in-place Radix-2 FFT.
        for i in 0..FFT_SIZE {
            self.re[i] = samples[i] * self.hann[i];
            self.im[i] = 0.0;
        }
        fft_in_place(&mut self.re, &mut self.im);

        // 3. Aggregate per-band RMS magnitude & apply smooth AGC + logarithmic compression.
        let norm = 2.0 / (FFT_SIZE as f32);
        let mut raw = [0.0f32; BAND_COUNT];
        let mut frame_max = 0.0f32;

        for b in 0..BAND_COUNT {
            let (lo, hi) = self.band_ranges[b];
            let mut acc = 0.0f32;
            let count = (hi - lo).max(1) as f32;
            for k in lo..hi {
                let mag = (self.re[k] * self.re[k] + self.im[k] * self.im[k]).sqrt() * norm;
                acc += mag * mag;
            }
            let band_val = (acc / count).sqrt() * self.band_tilt[b];
            // Soft log curve so both quiet details and loud bass hit cleanly
            let shaped = (1.0 + band_val * 28.0).ln();
            raw[b] = shaped;
            if shaped > frame_max {
                frame_max = shaped;
            }
        }

        // Smooth auto-gain control so quiet lo-fi and loud EDM both look full and balanced.
        if active {
            if frame_max > self.agc_peak {
                self.agc_peak = self.agc_peak * 0.75 + frame_max * 0.25;
            } else {
                self.agc_peak = (self.agc_peak * 0.992).max(0.22);
            }
        } else {
            self.agc_peak = (self.agc_peak * 0.98).max(0.25);
        }

        let inv_peak = 1.0 / self.agc_peak.max(0.18);
        let mut out_bands = [0u8; BAND_COUNT];
        for b in 0..BAND_COUNT {
            let target = if active {
                (raw[b] * inv_peak).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let prev = self.smooth_bands[b];
            // Fast punchy attack, smooth Winamp decay
            let alpha = if target > prev { 0.62 } else { 0.22 };
            let next = prev + (target - prev) * alpha;
            self.smooth_bands[b] = if next < 0.004 { 0.0 } else { next };
            out_bands[b] = (self.smooth_bands[b] * 255.0).round().clamp(0.0, 255.0) as u8;
        }

        // 4. Zero-crossing-aligned 32-point oscilloscope waveform.
        let mut out_wave = [0i8; WAVE_COUNT];
        if active {
            let mut trigger = 0usize;
            let search_end = FFT_SIZE / 2;
            for i in 1..search_end {
                if samples[i - 1] <= 0.0 && samples[i] > 0.0 {
                    trigger = i;
                    break;
                }
            }
            // Span ~320 samples (~7.2ms, ~1 cycle of 140Hz) for crisp musical waveform shapes.
            let span = 320usize;
            let gain = (0.45 / rms.max(0.04)).clamp(0.9, 6.0);
            for (idx, slot) in out_wave.iter_mut().enumerate() {
                let pos = trigger + (idx * span) / WAVE_COUNT;
                let s = samples[pos.min(FFT_SIZE - 1)] * gain;
                *slot = (s.clamp(-1.0, 1.0) * 127.0).round() as i8;
            }
        }

        (out_bands, out_wave, active)
    }
}

/// In-place iterative Radix-2 Cooley-Tukey FFT (`re.len()` must be a power of two).
fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    debug_assert!(n.is_power_of_two());

    // Bit-reversal permutation
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let ang = -2.0 * std::f32::consts::PI / (len as f32);
        let wlen_re = ang.cos();
        let wlen_im = ang.sin();

        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0f32;
            let mut w_im = 0.0f32;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;

                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;

                let next_w_re = w_re * wlen_re - w_im * wlen_im;
                let next_w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_w_re;
                w_im = next_w_im;
            }
            i += len;
        }
        len <<= 1;
    }
}

// ============================================================================
// macOS Core Audio Process Tap (system audio) Capture
// ============================================================================

#[cfg(target_os = "macos")]
mod macos_tap {
    //! A private, unmuted, mono global process tap is attached to a private aggregate
    //! device; its IOProc copies samples into a lock-free ring that the analysis thread
    //! drains into [`FftAnalyzer`]. The tap is rebuilt when the default output device
    //! changes or the audio stream stalls (e.g. headphones disconnected).
    //!
    //! macOS bug workaround: if any app's microphone stops while a global tap exists, that
    //! app's *next* microphone start hangs inside coreaudiod until the tap is destroyed
    //! (Google Meet's second getUserMedia never resolved, in Rowser and in Chrome alike).
    //! Destroying the tap releases such a hang. So the visualizer pauses while any
    //! microphone or camera is in use (any app, including Rowser's own calls): the tap is
    //! torn down as soon as capture starts and recreated after capture has been idle for a
    //! few seconds.

    use super::{BAND_COUNT, FFT_SIZE, FftAnalyzer, HOP_SIZE, SharedAudioState, WAVE_COUNT};
    use objc2::msg_send;
    use objc2::rc::{Allocated, Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUUID};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    type OSStatus = i32;
    type AudioObjectID = u32;
    type IoProcId = *mut c_void;
    type IoProc = unsafe extern "C" fn(
        AudioObjectID,
        *const c_void,
        *const AudioBufferList,
        *const c_void,
        *mut AudioBufferList,
        *const c_void,
        *mut c_void,
    ) -> OSStatus;

    type PropertyListener = unsafe extern "C" fn(
        AudioObjectID,
        u32,
        *const PropertyAddress,
        *mut c_void,
    ) -> OSStatus;

    #[repr(C)]
    struct PropertyAddress {
        selector: u32,
        scope: u32,
        element: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct StreamDescription {
        sample_rate: f64,
        format_id: u32,
        format_flags: u32,
        bytes_per_packet: u32,
        frames_per_packet: u32,
        bytes_per_frame: u32,
        channels_per_frame: u32,
        bits_per_channel: u32,
        reserved: u32,
    }

    #[repr(C)]
    struct AudioBuffer {
        channels: u32,
        byte_size: u32,
        data: *mut c_void,
    }

    #[repr(C)]
    struct AudioBufferList {
        count: u32,
        buffers: [AudioBuffer; 1],
    }

    const fn fourcc(code: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*code)
    }

    const SYSTEM_OBJECT: AudioObjectID = 1;
    const SCOPE_GLOBAL: u32 = fourcc(b"glob");
    const DEFAULT_OUTPUT_DEVICE: u32 = fourcc(b"dOut");
    const HARDWARE_DEVICES: u32 = fourcc(b"dev#");
    const DEVICE_STREAMS: u32 = fourcc(b"stm#");
    const DEVICE_RUNNING_SOMEWHERE: u32 = fourcc(b"gone");
    const SCOPE_INPUT: u32 = fourcc(b"inpt");
    const TAP_FORMAT: u32 = fourcc(b"tfmt");
    const FORMAT_LINEAR_PCM: u32 = fourcc(b"lpcm");
    const FORMAT_FLAG_FLOAT: u32 = 1;

    // CoreMediaIO (cameras) uses the same object/property model as the CoreAudio HAL.
    #[link(name = "CoreMediaIO", kind = "framework")]
    unsafe extern "C" {
        fn CMIOObjectGetPropertyDataSize(
            object: u32,
            address: *const PropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            data_size: *mut u32,
        ) -> OSStatus;
        fn CMIOObjectGetPropertyData(
            object: u32,
            address: *const PropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            data_size: u32,
            data_used: *mut u32,
            data: *mut c_void,
        ) -> OSStatus;
    }

    /// True if any process is using a camera.
    fn camera_running() -> bool {
        let all = PropertyAddress { selector: HARDWARE_DEVICES, scope: SCOPE_GLOBAL, element: 0 };
        let mut size = 0u32;
        if unsafe { CMIOObjectGetPropertyDataSize(SYSTEM_OBJECT, &all, 0, std::ptr::null(), &mut size) } != 0 {
            return false;
        }
        let mut ids = vec![0u32; size as usize / 4];
        let mut used = 0u32;
        if unsafe {
            CMIOObjectGetPropertyData(
                SYSTEM_OBJECT,
                &all,
                0,
                std::ptr::null(),
                size,
                &mut used,
                ids.as_mut_ptr().cast(),
            )
        } != 0
        {
            return false;
        }
        ids.truncate(used as usize / 4);
        let running = PropertyAddress { selector: DEVICE_RUNNING_SOMEWHERE, scope: SCOPE_GLOBAL, element: 0 };
        ids.iter().any(|&id| {
            let mut on = 0u32;
            let mut used = 0u32;
            let status = unsafe {
                CMIOObjectGetPropertyData(
                    id,
                    &running,
                    0,
                    std::ptr::null(),
                    4,
                    &mut used,
                    (&mut on as *mut u32).cast(),
                )
            };
            status == 0 && on != 0
        })
    }

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyData(
            object: AudioObjectID,
            address: *const PropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            data_size: *mut u32,
            data: *mut c_void,
        ) -> OSStatus;
        fn AudioObjectGetPropertyDataSize(
            object: AudioObjectID,
            address: *const PropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            data_size: *mut u32,
        ) -> OSStatus;
        fn AudioObjectAddPropertyListener(
            object: AudioObjectID,
            address: *const PropertyAddress,
            listener: PropertyListener,
            client_data: *mut c_void,
        ) -> OSStatus;
        fn AudioObjectRemovePropertyListener(
            object: AudioObjectID,
            address: *const PropertyAddress,
            listener: PropertyListener,
            client_data: *mut c_void,
        ) -> OSStatus;
        fn AudioHardwareCreateAggregateDevice(
            description: *const AnyObject,
            device: *mut AudioObjectID,
        ) -> OSStatus;
        fn AudioHardwareDestroyAggregateDevice(device: AudioObjectID) -> OSStatus;
        fn AudioDeviceCreateIOProcID(
            device: AudioObjectID,
            proc_: IoProc,
            client_data: *mut c_void,
            proc_id: *mut IoProcId,
        ) -> OSStatus;
        fn AudioDeviceDestroyIOProcID(device: AudioObjectID, proc_id: IoProcId) -> OSStatus;
        fn AudioDeviceStart(device: AudioObjectID, proc_id: IoProcId) -> OSStatus;
        fn AudioDeviceStop(device: AudioObjectID, proc_id: IoProcId) -> OSStatus;
    }

    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
    }
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

    type CreateProcessTapFn =
        unsafe extern "C" fn(*const AnyObject, *mut AudioObjectID) -> OSStatus;
    type DestroyProcessTapFn = unsafe extern "C" fn(AudioObjectID) -> OSStatus;

    /// Process taps exist only on macOS 14.2+; resolve at runtime so older systems still launch.
    fn tap_api() -> Option<(CreateProcessTapFn, DestroyProcessTapFn)> {
        unsafe {
            let create = dlsym(RTLD_DEFAULT, c"AudioHardwareCreateProcessTap".as_ptr());
            let destroy = dlsym(RTLD_DEFAULT, c"AudioHardwareDestroyProcessTap".as_ptr());
            if create.is_null() || destroy.is_null() || AnyClass::get(c"CATapDescription").is_none()
            {
                return None;
            }
            Some((
                std::mem::transmute::<*mut c_void, CreateProcessTapFn>(create),
                std::mem::transmute::<*mut c_void, DestroyProcessTapFn>(destroy),
            ))
        }
    }

    fn get_property<T>(object: AudioObjectID, selector: u32, out: &mut T) -> Result<(), OSStatus> {
        let address = PropertyAddress {
            selector,
            scope: SCOPE_GLOBAL,
            element: 0,
        };
        let mut size = std::mem::size_of::<T>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                object,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                (out as *mut T).cast(),
            )
        };
        if status == 0 { Ok(()) } else { Err(status) }
    }

    fn default_output_device() -> Option<AudioObjectID> {
        let mut device: AudioObjectID = 0;
        get_property(SYSTEM_OBJECT, DEFAULT_OUTPUT_DEVICE, &mut device).ok()?;
        (device != 0).then_some(device)
    }

    /// Every device that has input streams (microphones, interfaces, virtual inputs).
    fn input_devices() -> Vec<AudioObjectID> {
        let all = PropertyAddress { selector: HARDWARE_DEVICES, scope: SCOPE_GLOBAL, element: 0 };
        let mut size = 0u32;
        let status = unsafe {
            AudioObjectGetPropertyDataSize(SYSTEM_OBJECT, &all, 0, std::ptr::null(), &mut size)
        };
        if status != 0 || size == 0 {
            return Vec::new();
        }
        let mut ids = vec![0 as AudioObjectID; size as usize / std::mem::size_of::<AudioObjectID>()];
        let status = unsafe {
            AudioObjectGetPropertyData(
                SYSTEM_OBJECT,
                &all,
                0,
                std::ptr::null(),
                &mut size,
                ids.as_mut_ptr().cast(),
            )
        };
        if status != 0 {
            return Vec::new();
        }
        ids.truncate(size as usize / std::mem::size_of::<AudioObjectID>());
        ids.retain(|&id| {
            let streams = PropertyAddress { selector: DEVICE_STREAMS, scope: SCOPE_INPUT, element: 0 };
            let mut bytes = 0u32;
            let status = unsafe {
                AudioObjectGetPropertyDataSize(id, &streams, 0, std::ptr::null(), &mut bytes)
            };
            status == 0 && bytes > 0
        });
        ids
    }

    /// Watches input devices' "running somewhere" flags (any process using a microphone).
    struct InputActivityWatcher {
        devices: Vec<AudioObjectID>,
        changed: *const AtomicBool,
    }

    unsafe extern "C" fn on_input_activity(
        _object: AudioObjectID,
        _count: u32,
        _addresses: *const PropertyAddress,
        client_data: *mut c_void,
    ) -> OSStatus {
        unsafe { &*(client_data as *const AtomicBool) }.store(true, Ordering::Release);
        0
    }

    impl InputActivityWatcher {
        fn new() -> Self {
            let changed = Arc::into_raw(Arc::new(AtomicBool::new(false)));
            let address = Self::address();
            let devices = input_devices()
                .into_iter()
                .filter(|&id| unsafe {
                    AudioObjectAddPropertyListener(id, &address, on_input_activity, changed as *mut c_void)
                        == 0
                })
                .collect();
            Self { devices, changed }
        }

        fn address() -> PropertyAddress {
            PropertyAddress { selector: DEVICE_RUNNING_SOMEWHERE, scope: SCOPE_GLOBAL, element: 0 }
        }

        /// True if any input device changed running state since the last call.
        fn take_changed(&self) -> bool {
            unsafe { &*self.changed }.swap(false, Ordering::AcqRel)
        }

        /// True if any process is using a microphone or a camera.
        fn capture_active(&self) -> bool {
            self.devices.iter().any(|&id| {
                let mut running = 0u32;
                get_property(id, DEVICE_RUNNING_SOMEWHERE, &mut running).is_ok() && running != 0
            }) || camera_running()
        }
    }

    impl Drop for InputActivityWatcher {
        fn drop(&mut self) {
            let address = Self::address();
            for &id in &self.devices {
                unsafe {
                    AudioObjectRemovePropertyListener(
                        id,
                        &address,
                        on_input_activity,
                        self.changed as *mut c_void,
                    );
                }
            }
            // Listeners are removed, so the HAL no longer references the flag.
            drop(unsafe { Arc::from_raw(self.changed) });
        }
    }

    /// Single-producer (IOProc) / single-consumer (analysis thread) sample ring.
    struct SampleRing {
        samples: Box<[AtomicU32]>,
        written: AtomicUsize,
        callbacks: AtomicU64,
    }

    const RING_LEN: usize = 1 << 15;

    impl SampleRing {
        fn new() -> Self {
            Self {
                samples: (0..RING_LEN).map(|_| AtomicU32::new(0)).collect(),
                written: AtomicUsize::new(0),
                callbacks: AtomicU64::new(0),
            }
        }
    }

    /// Realtime IOProc: mix every input channel down to mono and publish it. No locks or allocation.
    unsafe extern "C" fn io_proc(
        _device: AudioObjectID,
        _now: *const c_void,
        input: *const AudioBufferList,
        _input_time: *const c_void,
        _output: *mut AudioBufferList,
        _output_time: *const c_void,
        client_data: *mut c_void,
    ) -> OSStatus {
        let ring = unsafe { &*(client_data as *const SampleRing) };
        ring.callbacks.fetch_add(1, Ordering::Relaxed);
        let Some(list) = (unsafe { input.as_ref() }) else {
            return 0;
        };
        let buffers =
            unsafe { std::slice::from_raw_parts(list.buffers.as_ptr(), list.count as usize) };

        let mut frames = usize::MAX;
        let mut total_channels = 0usize;
        for b in buffers {
            if b.data.is_null() || b.channels == 0 {
                continue;
            }
            frames = frames.min(b.byte_size as usize / (4 * b.channels as usize));
            total_channels += b.channels as usize;
        }
        if total_channels == 0 || frames == usize::MAX {
            return 0;
        }

        let scale = 1.0 / total_channels as f32;
        let start = ring.written.load(Ordering::Relaxed);
        for frame in 0..frames {
            let mut sum = 0.0f32;
            for b in buffers {
                if b.data.is_null() || b.channels == 0 {
                    continue;
                }
                let ch = b.channels as usize;
                let data = b.data as *const f32;
                for c in 0..ch {
                    sum += unsafe { *data.add(frame * ch + c) };
                }
            }
            let s = sum * scale;
            let s = if s.is_finite() { s } else { 0.0 };
            ring.samples[(start + frame) % RING_LEN].store(s.to_bits(), Ordering::Relaxed);
        }
        ring.written.store(start + frames, Ordering::Release);
        0
    }

    struct TapSession {
        destroy_tap: DestroyProcessTapFn,
        tap: AudioObjectID,
        aggregate: AudioObjectID,
        proc_id: IoProcId,
        ring: *const SampleRing,
        sample_rate: f32,
        output_device: Option<AudioObjectID>,
    }

    impl TapSession {
        fn start() -> Result<Self, String> {
            let (create_tap, destroy_tap) =
                tap_api().ok_or("Core Audio process taps require macOS 14.2+")?;
            autoreleasepool(|_| unsafe {
                let cls = AnyClass::get(c"CATapDescription").ok_or("CATapDescription missing")?;
                let no_exclusions = NSArray::<NSNumber>::new();
                let alloc: Allocated<AnyObject> = msg_send![cls, alloc];
                let desc: Option<Retained<AnyObject>> =
                    msg_send![alloc, initMonoGlobalTapButExcludeProcesses: &*no_exclusions];
                let desc = desc.ok_or("failed to create CATapDescription")?;
                let _: () = msg_send![&*desc, setPrivate: true];
                let _: () = msg_send![&*desc, setName: &*NSString::from_str("Rowser Visualizer")];
                let uuid: Retained<NSUUID> = msg_send![&*desc, UUID];
                let tap_uid = uuid.UUIDString();

                let mut tap: AudioObjectID = 0;
                let status = create_tap(&*desc, &mut tap);
                if status != 0 || tap == 0 {
                    return Err(format!("AudioHardwareCreateProcessTap failed ({status})"));
                }

                let mut session = Self {
                    destroy_tap,
                    tap,
                    aggregate: 0,
                    proc_id: std::ptr::null_mut(),
                    ring: std::ptr::null(),
                    sample_rate: 48_000.0,
                    output_device: default_output_device(),
                };

                let mut format = StreamDescription::default();
                if get_property(tap, TAP_FORMAT, &mut format).is_ok() {
                    if format.format_id != FORMAT_LINEAR_PCM
                        || format.format_flags & FORMAT_FLAG_FLOAT == 0
                        || format.bits_per_channel != 32
                    {
                        return Err("unexpected (non-float32) tap format".to_string());
                    }
                    if format.sample_rate > 0.0 {
                        session.sample_rate = format.sample_rate as f32;
                    }
                }

                let key = NSString::from_str;
                let yes = NSNumber::new_bool(true);
                let no = NSNumber::new_bool(false);
                let tap_entry = NSDictionary::<NSString, AnyObject>::from_slices(
                    &[&*key("uid"), &*key("drift")],
                    &[&*tap_uid, &*yes],
                );
                let taps = NSArray::<AnyObject>::from_slice(&[&*tap_entry]);
                let aggregate_uid = key(&format!("io.rowser.visualizer.{}", tap_uid));
                let name = key("Rowser Visualizer Tap");

                let keys: Vec<Retained<NSString>> = vec![
                    key("name"),
                    key("uid"),
                    key("private"),
                    key("stacked"),
                    key("tapautostart"),
                    key("taps"),
                ];
                let values: Vec<Retained<AnyObject>> = vec![
                    Retained::into_super(Retained::into_super(name)),
                    Retained::into_super(Retained::into_super(aggregate_uid)),
                    Retained::into_super(Retained::into_super(Retained::into_super(yes.clone()))),
                    Retained::into_super(Retained::into_super(Retained::into_super(no))),
                    Retained::into_super(Retained::into_super(Retained::into_super(yes))),
                    Retained::into_super(Retained::into_super(taps)),
                ];
                // Tap-only aggregate. Adding the output device as a (clock) sub-device kept that
                // hardware's IO running inside our aggregate, which made other apps' microphone
                // restarts hang in coreaudiod (e.g. the second getUserMedia in Google Meet, in
                // Rowser and in Chrome alike) for as long as Rowser was open.
                let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
                let value_refs: Vec<&AnyObject> = values.iter().map(|v| &**v).collect();
                let description =
                    NSDictionary::<NSString, AnyObject>::from_slices(&key_refs, &value_refs);

                let status = AudioHardwareCreateAggregateDevice(
                    (&*description as *const NSDictionary<NSString, AnyObject>).cast(),
                    &mut session.aggregate,
                );
                if status != 0 || session.aggregate == 0 {
                    return Err(format!(
                        "AudioHardwareCreateAggregateDevice failed ({status})"
                    ));
                }

                session.ring = Arc::into_raw(Arc::new(SampleRing::new()));
                let status = AudioDeviceCreateIOProcID(
                    session.aggregate,
                    io_proc,
                    session.ring as *mut c_void,
                    &mut session.proc_id,
                );
                if status != 0 || session.proc_id.is_null() {
                    session.proc_id = std::ptr::null_mut();
                    return Err(format!("AudioDeviceCreateIOProcID failed ({status})"));
                }
                let status = AudioDeviceStart(session.aggregate, session.proc_id);
                if status != 0 {
                    return Err(format!("AudioDeviceStart failed ({status})"));
                }
                Ok(session)
            })
        }

        fn ring(&self) -> &SampleRing {
            unsafe { &*self.ring }
        }
    }

    impl Drop for TapSession {
        fn drop(&mut self) {
            unsafe {
                if !self.proc_id.is_null() {
                    AudioDeviceStop(self.aggregate, self.proc_id);
                    AudioDeviceDestroyIOProcID(self.aggregate, self.proc_id);
                }
                if self.aggregate != 0 {
                    AudioHardwareDestroyAggregateDevice(self.aggregate);
                }
                if self.tap != 0 {
                    (self.destroy_tap)(self.tap);
                }
                // The IOProc is destroyed, so nothing else references the ring now.
                if !self.ring.is_null() {
                    drop(Arc::from_raw(self.ring));
                }
            }
        }
    }

    fn clear(state: &Mutex<SharedAudioState>) {
        if let Ok(mut st) = state.lock() {
            st.bands = [0; BAND_COUNT];
            st.wave = [0; WAVE_COUNT];
            st.active = false;
        }
    }

    fn sleep_unless_stopped(stop: &AtomicBool, total: Duration) {
        let deadline = Instant::now() + total;
        while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub(super) fn audio_fft_loop(state: Arc<Mutex<SharedAudioState>>, stop: Arc<AtomicBool>) {
        if tap_api().is_none() {
            eprintln!("[rowser] audio visualizer: system audio capture requires macOS 14.2+");
            return;
        }
        let mut last_error = String::new();
        while !stop.load(Ordering::Acquire) {
            let watcher = InputActivityWatcher::new();
            if !wait_for_idle_capture(&watcher, &stop) {
                break;
            }
            watcher.take_changed();
            let session = match TapSession::start() {
                Ok(s) => s,
                Err(err) => {
                    if err != last_error {
                        eprintln!("[rowser] audio visualizer: {err}");
                        last_error = err;
                    }
                    sleep_unless_stopped(&stop, Duration::from_secs(5));
                    continue;
                }
            };
            last_error.clear();
            run_session(&session, &state, &stop, &watcher);
            drop(session);
            clear(&state);
            sleep_unless_stopped(&stop, Duration::from_millis(500));
        }
    }

    /// Waits until no microphone or camera has been in use for a few seconds.
    /// Returns `false` if Rowser is shutting down.
    fn wait_for_idle_capture(watcher: &InputActivityWatcher, stop: &AtomicBool) -> bool {
        const SETTLE: Duration = Duration::from_secs(3);
        let mut idle_since: Option<Instant> = None;
        while !stop.load(Ordering::Acquire) {
            if watcher.take_changed() || watcher.capture_active() {
                idle_since = None;
            } else if idle_since.get_or_insert_with(Instant::now).elapsed() >= SETTLE {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// Drains the ring into the analyzer until stopped, a microphone or camera starts
    /// being used, the output device changes, or the stream stalls after having run
    /// (device unplugged / audio server restart).
    fn run_session(
        session: &TapSession,
        state: &Mutex<SharedAudioState>,
        stop: &AtomicBool,
        inputs: &InputActivityWatcher,
    ) {
        let ring = session.ring();
        let mut analyzer = FftAnalyzer::with_sample_rate(session.sample_rate);
        let mut window = [0.0f32; FFT_SIZE];
        let mut read = ring.written.load(Ordering::Acquire);
        let mut last_callbacks = 0u64;
        let mut last_progress = Instant::now();
        let mut last_device_check = Instant::now();
        let mut last_input_check = Instant::now();

        while !stop.load(Ordering::Acquire) {
            let written = ring.written.load(Ordering::Acquire);
            if written.wrapping_sub(read) > RING_LEN / 2 {
                read = written - HOP_SIZE; // fell behind; skip to fresh audio
            }
            while written.wrapping_sub(read) >= HOP_SIZE {
                window.copy_within(HOP_SIZE..FFT_SIZE, 0);
                for (i, slot) in window[FFT_SIZE - HOP_SIZE..].iter_mut().enumerate() {
                    *slot =
                        f32::from_bits(ring.samples[(read + i) % RING_LEN].load(Ordering::Relaxed));
                }
                read += HOP_SIZE;
                let (bands, wave, active) = analyzer.process(&window);
                if let Ok(mut st) = state.lock() {
                    st.bands = bands;
                    st.wave = wave;
                    st.active = active;
                }
            }

            // Pause for any mic/camera use. Poll every 50 ms too: listener callbacks arrive
            // late, via the main thread's run loop, which is busy running CEF.
            if inputs.take_changed()
                || (last_input_check.elapsed() >= Duration::from_millis(50) && {
                    last_input_check = Instant::now();
                    inputs.capture_active()
                })
            {
                return;
            }
            let callbacks = ring.callbacks.load(Ordering::Relaxed);
            if callbacks != last_callbacks {
                last_callbacks = callbacks;
                last_progress = Instant::now();
            } else if callbacks > 0 && last_progress.elapsed() > Duration::from_secs(3) {
                return; // stream died; rebuild
            }
            if last_device_check.elapsed() > Duration::from_secs(1) {
                last_device_check = Instant::now();
                if default_output_device() != session.output_device {
                    return; // follow the user to the new output device
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

// ============================================================================
// Linux PipeWire / PulseAudio Monitor Capture + MPRIS D-Bus Now-Playing
// ============================================================================

#[cfg(target_os = "linux")]
fn linux_audio_fft_loop(
    state: Arc<Mutex<SharedAudioState>>,
    stop: Arc<AtomicBool>,
    child_pid: Arc<std::sync::atomic::AtomicU32>,
) {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let mut analyzer = FftAnalyzer::new();
    let mut ring = [0.0f32; FFT_SIZE];
    let mut hop_bytes = [0u8; HOP_SIZE * 4];

    while !stop.load(Ordering::Acquire) {
        let mut child = match Command::new("parec")
            .args([
                "--format=float32le",
                "--rate=44100",
                "--channels=1",
                "--latency-msec=20",
                "-d",
                "@DEFAULT_MONITOR@",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => {
                // parec not installed or PulseAudio/PipeWire unavailable; back off cleanly.
                for _ in 0..20 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                continue;
            }
        };

        child_pid.store(child.id(), Ordering::Release);

        if let Some(mut stdout) = child.stdout.take() {
            while !stop.load(Ordering::Acquire) {
                if stdout.read_exact(&mut hop_bytes).is_err() {
                    break;
                }
                // Shift previous 512 samples left and append new 512 samples (50% overlap)
                ring.copy_within(HOP_SIZE..FFT_SIZE, 0);
                for (i, chunk) in hop_bytes.chunks_exact(4).enumerate() {
                    let s = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    ring[HOP_SIZE + i] = if s.is_finite() { s } else { 0.0 };
                }

                let (bands, wave, active) = analyzer.process(&ring);
                if let Ok(mut st) = state.lock() {
                    st.bands = bands;
                    st.wave = wave;
                    st.active = active;
                }
            }
        }

        child_pid.store(0, Ordering::Release);
        let _ = child.kill();
        let _ = child.wait();

        if let Ok(mut st) = state.lock() {
            st.bands = [0; BAND_COUNT];
            st.wave = [0; WAVE_COUNT];
            st.active = false;
        }

        if !stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(800));
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct MprisTrackInfo {
    source: String,
    track: String,
    playing: bool,
}

#[cfg(target_os = "linux")]
fn linux_mpris_loop(state: Arc<Mutex<SharedAudioState>>, stop: Arc<AtomicBool>) {
    use std::time::Duration;

    while !stop.load(Ordering::Acquire) {
        let info = query_active_mpris_player();
        if let Ok(mut st) = state.lock() {
            if let Some(m) = info {
                st.source = m.source;
                st.track = m.track;
                st.mpris_playing = m.playing;
            } else {
                st.source.clear();
                st.track.clear();
                st.mpris_playing = false;
            }
        }

        // Sleep ~1.5s in short increments so shutdown exits promptly.
        for _ in 0..6 {
            if stop.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

#[cfg(target_os = "linux")]
fn query_active_mpris_player() -> Option<MprisTrackInfo> {
    use std::process::{Command, Stdio};

    let list_out = Command::new("busctl")
        .args(["--user", "list", "--no-pager", "--no-legend"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !list_out.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&list_out.stdout);
    let mut players: Vec<String> = stdout
        .lines()
        .filter_map(|line| {
            let name = line.split_whitespace().next()?;
            if name.starts_with("org.mpris.MediaPlayer2.") {
                Some(name.to_string())
            } else {
                None
            }
        })
        .collect();

    if players.is_empty() {
        return None;
    }

    // Prioritize Spotify first, then Rowser/Chromium, then any other media player.
    players.sort_by_key(|name| {
        let low = name.to_ascii_lowercase();
        if low.contains("spotify") {
            0
        } else if low.contains("chromium") || low.contains("rowser") {
            1
        } else {
            2
        }
    });

    let mut paused_fallback: Option<MprisTrackInfo> = None;

    for bus_name in players {
        let status_out = Command::new("busctl")
            .args([
                "--user",
                "--json=short",
                "get-property",
                &bus_name,
                "/org/mpris/MediaPlayer2",
                "org.mpris.MediaPlayer2.Player",
                "PlaybackStatus",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok();
        let status = status_out
            .filter(|o| o.status.success())
            .and_then(|o| parse_mpris_status_json(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default();

        if status != "Playing" && status != "Paused" {
            continue;
        }

        let meta_out = Command::new("busctl")
            .args([
                "--user",
                "--json=short",
                "get-property",
                &bus_name,
                "/org/mpris/MediaPlayer2",
                "org.mpris.MediaPlayer2.Player",
                "Metadata",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok();

        let (title, artist, url) = meta_out
            .filter(|o| o.status.success())
            .map(|o| parse_mpris_metadata_json(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default();

        let source = infer_mpris_source(&bus_name, &url, &title);
        let track = format_track_label(&artist, &title);
        let info = MprisTrackInfo {
            source,
            track,
            playing: status == "Playing",
        };

        if info.playing {
            return Some(info);
        }
        if paused_fallback.is_none() && !info.track.is_empty() {
            paused_fallback = Some(info);
        }
    }

    paused_fallback
}

#[cfg(any(target_os = "linux", test))]
fn parse_mpris_status_json(raw: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    val.get("data")?.as_str().map(|s| s.to_string())
}

#[cfg(any(target_os = "linux", test))]
fn parse_mpris_metadata_json(raw: &str) -> (String, String, String) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return (String::new(), String::new(), String::new());
    };
    let Some(map) = val.get("data").and_then(|d| d.as_object()) else {
        return (String::new(), String::new(), String::new());
    };

    let title = map
        .get("xesam:title")
        .and_then(|v| v.get("data"))
        .and_then(|d| d.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let artist = map
        .get("xesam:artist")
        .and_then(|v| v.get("data"))
        .and_then(|d| {
            if let Some(arr) = d.as_array() {
                let joined = arr
                    .iter()
                    .filter_map(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ");
                Some(joined)
            } else {
                d.as_str().map(|s| s.trim().to_string())
            }
        })
        .unwrap_or_default();

    let url = map
        .get("xesam:url")
        .and_then(|v| v.get("data"))
        .and_then(|d| d.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    (title, artist, url)
}

#[cfg(any(target_os = "linux", test))]
fn infer_mpris_source(bus_name: &str, url: &str, title: &str) -> String {
    let low_bus = bus_name.to_ascii_lowercase();
    let low_url = url.to_ascii_lowercase();
    let low_title = title.to_ascii_lowercase();

    if low_bus.contains("spotify") || low_url.contains("spotify.com") {
        "SPOTIFY".to_string()
    } else if low_url.contains("music.youtube.com") {
        "YT MUSIC".to_string()
    } else if low_url.contains("youtube.com")
        || low_url.contains("youtu.be")
        || low_title.ends_with("- youtube")
    {
        "YOUTUBE".to_string()
    } else if low_url.contains("twitch.tv") {
        "TWITCH".to_string()
    } else if low_url.contains("soundcloud.com") {
        "SOUNDCLOUD".to_string()
    } else if low_url.contains("x.com") || low_url.contains("twitter.com") {
        "X MEDIA".to_string()
    } else if low_bus.contains("chromium") || low_bus.contains("rowser") {
        "BROWSER".to_string()
    } else if low_bus.contains("mpv") {
        "MPV".to_string()
    } else if low_bus.contains("vlc") {
        "VLC".to_string()
    } else {
        bus_name
            .strip_prefix("org.mpris.MediaPlayer2.")
            .and_then(|rest| rest.split('.').next())
            .unwrap_or("MEDIA")
            .to_ascii_uppercase()
    }
}

#[cfg(any(target_os = "linux", test))]
fn format_track_label(artist: &str, title: &str) -> String {
    let a = artist.trim();
    let t = title.trim();
    match (a.is_empty(), t.is_empty()) {
        (true, true) => String::new(),
        (true, false) => t.to_string(),
        (false, true) => a.to_string(),
        (false, false) => {
            if t.to_ascii_lowercase().contains(&a.to_ascii_lowercase()) {
                t.to_string()
            } else {
                format!("{a} — {t}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_analyzer_detects_sine_wave_and_silence() {
        let mut analyzer = FftAnalyzer::new();

        // Silence produces inactive zeroed bands.
        let silence = [0.0f32; FFT_SIZE];
        let (bands, wave, active) = analyzer.process(&silence);
        assert!(!active);
        assert!(bands.iter().all(|&b| b == 0));
        assert!(wave.iter().all(|&w| w == 0));

        // Pure 440 Hz tone should light up low-mid bands and mark active.
        let mut tone = [0.0f32; FFT_SIZE];
        for (i, slot) in tone.iter_mut().enumerate() {
            *slot = 0.5 * (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / SAMPLE_RATE).sin();
        }
        let mut bands = [0u8; BAND_COUNT];
        let mut active = false;
        let mut wave = [0i8; WAVE_COUNT];
        for _ in 0..6 {
            let res = analyzer.process(&tone);
            bands = res.0;
            wave = res.1;
            active = res.2;
        }
        assert!(active);
        let peak_idx = bands
            .iter()
            .enumerate()
            .max_by_key(|&(_, v)| v)
            .map(|(i, _)| i)
            .unwrap();
        // 440 Hz sits around bands 8..11 on a 42..15500 Hz 24-band log scale.
        assert!(
            (6..=13).contains(&peak_idx),
            "expected 440Hz peak in mid-low band, got band {peak_idx}: {bands:?}"
        );
        assert!(bands[peak_idx] > 120);
        assert!(wave.iter().any(|&w| w.abs() > 30));
    }

    #[test]
    fn mpris_json_parsers_extract_spotify_and_youtube() {
        assert_eq!(
            parse_mpris_status_json(r#"{"type":"s","data":"Playing"}"#).as_deref(),
            Some("Playing")
        );

        let spotify_meta = r#"{
            "type": "a{sv}",
            "data": {
                "xesam:title": {"type": "s", "data": "Nightcall"},
                "xesam:artist": {"type": "as", "data": ["Kavinsky"]},
                "xesam:url": {"type": "s", "data": "https://open.spotify.com/track/123"}
            }
        }"#;
        let (title, artist, url) = parse_mpris_metadata_json(spotify_meta);
        assert_eq!(
            infer_mpris_source("org.mpris.MediaPlayer2.spotify", &url, &title),
            "SPOTIFY"
        );
        assert_eq!(format_track_label(&artist, &title), "Kavinsky — Nightcall");

        let yt_meta = r#"{
            "type": "a{sv}",
            "data": {
                "xesam:title": {"type": "s", "data": "Lofi Hip Hop Radio"},
                "xesam:artist": {"type": "as", "data": ["Lofi Girl"]},
                "xesam:url": {"type": "s", "data": "https://www.youtube.com/watch?v=jfKfPfyJRdk"}
            }
        }"#;
        let (yt_title, yt_artist, yt_url) = parse_mpris_metadata_json(yt_meta);
        assert_eq!(
            infer_mpris_source(
                "org.mpris.MediaPlayer2.chromium.instance123",
                &yt_url,
                &yt_title
            ),
            "YOUTUBE"
        );
        assert_eq!(
            format_track_label(&yt_artist, &yt_title),
            "Lofi Girl — Lofi Hip Hop Radio"
        );
    }
}
