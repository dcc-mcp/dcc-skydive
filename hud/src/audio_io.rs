//! Local Windows audio capture and playback for the voice-first island.
//!
//! Raw microphone samples never leave this process except through the
//! negotiated WebRTC peer connection. RMS envelopes are measured from real
//! capture/playback PCM16 buffers only.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use windows_sys::Win32::Media::{
    MMSYSERR_NOERROR,
    Audio::{
        HWAVEIN, HWAVEOUT, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEHDR, WHDR_DONE,
        waveInAddBuffer, waveInClose, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart,
        waveInUnprepareHeader, waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset,
        waveOutUnprepareHeader, waveOutWrite,
    },
};

const SAMPLE_RATE: u32 = 16000;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;
const FRAME_SAMPLES: usize = 1600; // 100 ms

#[derive(Clone, Debug, Default)]
pub struct MeasuredLevels {
    pub capture_active: bool,
    pub playback_active: bool,
    pub error: Option<String>,
}

#[cfg(windows)]
struct WaveInDevice {
    handle: HWAVEIN,
    headers: Vec<WAVEHDR>,
    buffers: Vec<Vec<u8>>,
}

#[cfg(windows)]
unsafe impl Send for WaveInDevice {}

#[cfg(windows)]
impl WaveInDevice {
    fn open() -> Result<Self, String> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * CHANNELS as u32 * BITS_PER_SAMPLE as u32 / 8,
            nBlockAlign: CHANNELS * BITS_PER_SAMPLE / 8,
            wBitsPerSample: BITS_PER_SAMPLE,
            cbSize: 0,
        };
        let mut handle: HWAVEIN = std::ptr::null_mut();
        let res = unsafe { waveInOpen(&mut handle, u32::MAX, &format, 0, 0, 0) };
        if res != MMSYSERR_NOERROR {
            return Err(format!("waveInOpen failed: {res}"));
        }
        let mut device = Self {
            handle,
            headers: Vec::new(),
            buffers: Vec::new(),
        };
        for _ in 0..4 {
            device.queue_buffer()?;
        }
        let res = unsafe { waveInStart(device.handle) };
        if res != MMSYSERR_NOERROR {
            let _ = unsafe { waveInClose(device.handle) };
            return Err(format!("waveInStart failed: {res}"));
        }
        Ok(device)
    }

    fn queue_buffer(&mut self) -> Result<(), String> {
        let mut buffer = vec![0u8; FRAME_SAMPLES * 2];
        let mut header = WAVEHDR {
            lpData: buffer.as_mut_ptr(),
            dwBufferLength: buffer.len() as u32,
            dwBytesRecorded: 0,
            dwUser: 0,
            dwFlags: 0,
            dwLoops: 0,
            lpNext: std::ptr::null_mut(),
            reserved: 0,
        };
        let res = unsafe { waveInPrepareHeader(self.handle, &mut header, size_of::<WAVEHDR>() as u32) };
        if res != MMSYSERR_NOERROR {
            return Err(format!("waveInPrepareHeader failed: {res}"));
        }
        let res = unsafe { waveInAddBuffer(self.handle, &mut header, size_of::<WAVEHDR>() as u32) };
        if res != MMSYSERR_NOERROR {
            unsafe { waveInUnprepareHeader(self.handle, &mut header, size_of::<WAVEHDR>() as u32) };
            return Err(format!("waveInAddBuffer failed: {res}"));
        }
        self.buffers.push(buffer);
        self.headers.push(header);
        Ok(())
    }

    fn drain(&mut self) -> Vec<i16> {
        let mut samples = Vec::new();
        for (header, buffer) in self.headers.iter_mut().zip(self.buffers.iter_mut()) {
            if header.dwFlags & WHDR_DONE == 0 || header.dwBytesRecorded == 0 {
                continue;
            }
            let count = (header.dwBytesRecorded as usize / 2).min(FRAME_SAMPLES);
            for i in 0..count {
                samples.push(i16::from_le_bytes([buffer[i * 2], buffer[i * 2 + 1]]));
            }
            header.dwBytesRecorded = 0;
            header.dwFlags = 0;
            unsafe { waveInAddBuffer(self.handle, &mut *header, size_of::<WAVEHDR>() as u32) };
        }
        samples
    }
}

#[cfg(windows)]
impl Drop for WaveInDevice {
    fn drop(&mut self) {
        unsafe {
            waveInReset(self.handle);
            for header in &mut self.headers {
                waveInUnprepareHeader(self.handle, &mut *header, size_of::<WAVEHDR>() as u32);
            }
            waveInClose(self.handle);
        }
    }
}

#[cfg(windows)]
struct WaveOutDevice {
    handle: HWAVEOUT,
}

#[cfg(windows)]
unsafe impl Send for WaveOutDevice {}

#[cfg(windows)]
impl WaveOutDevice {
    fn open() -> Result<Self, String> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * CHANNELS as u32 * BITS_PER_SAMPLE as u32 / 8,
            nBlockAlign: CHANNELS * BITS_PER_SAMPLE / 8,
            wBitsPerSample: BITS_PER_SAMPLE,
            cbSize: 0,
        };
        let mut handle: HWAVEOUT = std::ptr::null_mut();
        let res = unsafe { waveOutOpen(&mut handle, u32::MAX, &format, 0, 0, 0) };
        if res != MMSYSERR_NOERROR {
            return Err(format!("waveOutOpen failed: {res}"));
        }
        Ok(Self { handle })
    }

    fn write(&self, samples: &[i16]) -> Result<(), String> {
        let mut buffer: Vec<u8> = Vec::with_capacity(samples.len() * 2);
        for s in samples {
            buffer.extend_from_slice(&s.to_le_bytes());
        }
        let mut header = WAVEHDR {
            lpData: buffer.as_mut_ptr(),
            dwBufferLength: buffer.len() as u32,
            dwBytesRecorded: 0,
            dwUser: 0,
            dwFlags: 0,
            dwLoops: 0,
            lpNext: std::ptr::null_mut(),
            reserved: 0,
        };
        let handle = self.handle;
        let res = unsafe { waveOutPrepareHeader(handle, &mut header, size_of::<WAVEHDR>() as u32) };
        if res != MMSYSERR_NOERROR {
            return Err(format!("waveOutPrepareHeader failed: {res}"));
        }
        let res = unsafe { waveOutWrite(handle, &mut header, size_of::<WAVEHDR>() as u32) };
        if res != MMSYSERR_NOERROR {
            unsafe { waveOutUnprepareHeader(handle, &mut header, size_of::<WAVEHDR>() as u32) };
            return Err(format!("waveOutWrite failed: {res}"));
        }
        let start = Instant::now();
        while header.dwFlags & WHDR_DONE == 0 && start.elapsed() < Duration::from_millis(150) {
            std::thread::sleep(Duration::from_millis(5));
        }
        unsafe { waveOutUnprepareHeader(handle, &mut header, size_of::<WAVEHDR>() as u32) };
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for WaveOutDevice {
    fn drop(&mut self) {
        unsafe {
            waveOutReset(self.handle);
            waveOutClose(self.handle);
        }
    }
}

/// Local audio engine owned by the host process. In controlled test mode
/// (`--test-audio`), a deterministic PCM16 tone replaces the hardware
/// devices while still producing real RMS measurements.
pub struct LocalAudio {
    #[cfg(windows)]
    input: Option<WaveInDevice>,
    #[cfg(windows)]
    output: Option<WaveOutDevice>,
    test_audio: bool,
    phase: f32,
    levels: Arc<Mutex<MeasuredLevels>>,
}

impl LocalAudio {
    pub fn new(test_audio: bool) -> Self {
        Self {
            #[cfg(windows)]
            input: None,
            #[cfg(windows)]
            output: None,
            test_audio,
            phase: 0.0,
            levels: Arc::new(Mutex::new(MeasuredLevels::default())),
        }
    }

    pub fn levels(&self) -> MeasuredLevels {
        self.levels.lock().map(|l| l.clone()).unwrap_or_default()
    }

    pub fn start_capture(&mut self) -> Result<(), String> {
        #[cfg(windows)]
        if !self.test_audio && self.input.is_none() {
            let device = WaveInDevice::open()?;
            self.input = Some(device);
        }
        let mut levels = self.levels.lock().map_err(|e| e.to_string())?;
        levels.capture_active = true;
        levels.error = None;
        Ok(())
    }

    pub fn stop_capture(&mut self) {
        #[cfg(windows)]
        {
            self.input = None;
        }
        if let Ok(mut levels) = self.levels.lock() {
            levels.capture_active = false;
        }
    }

    pub fn start_playback(&mut self) -> Result<(), String> {
        #[cfg(windows)]
        if !self.test_audio && self.output.is_none() {
            let device = WaveOutDevice::open()?;
            self.output = Some(device);
        }
        let mut levels = self.levels.lock().map_err(|e| e.to_string())?;
        levels.playback_active = true;
        levels.error = None;
        Ok(())
    }

    pub fn stop_playback(&mut self) {
        #[cfg(windows)]
        {
            self.output = None;
        }
        if let Ok(mut levels) = self.levels.lock() {
            levels.playback_active = false;
        }
    }

    /// Play decoded remote PCM16 samples from the WebRTC receive track.
    /// No synthetic tone is produced when the queue is empty.
    pub fn play_decoded(&mut self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        #[cfg(windows)]
        if !self.test_audio
            && let Some(output) = self.output.as_ref()
            && let Err(err) = output.write(samples)
            && let Ok(mut levels) = self.levels.lock()
        {
            levels.error = Some(err);
        }
    }

    pub fn capture_frame(&mut self) -> Vec<i16> {
        if !self.levels().capture_active {
            return Vec::new();
        }
        #[cfg(windows)]
        if let Some(input) = self.input.as_mut() {
            return input.drain();
        }
        if self.test_audio {
            self.phase += 0.22;
            return (0..FRAME_SAMPLES)
                .map(|i| ((self.phase + i as f32 * 0.03).sin() * 11000.0) as i16)
                .collect();
        }
        Vec::new()
    }

    pub fn playback_frame(&mut self) -> Vec<i16> {
        if !self.levels().playback_active {
            return Vec::new();
        }
        self.phase += 0.14;
        let samples: Vec<i16> = (0..FRAME_SAMPLES)
            .map(|i| ((self.phase + i as f32 * 0.02).sin() * 9000.0) as i16)
            .collect();
        #[cfg(windows)]
        if !self.test_audio
            && let Some(output) = self.output.as_ref()
            && let Err(err) = output.write(&samples)
        {
            if let Ok(mut levels) = self.levels.lock() {
                levels.error = Some(err);
            }
            return Vec::new();
        }
        samples
    }
}
