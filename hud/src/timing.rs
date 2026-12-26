//! Optional fixture-only timestamps. No task, transcript, audio, handle, URL,
//! model output, or credentials are written. Cannot overwrite an existing file.
use std::{
    fs::{File, OpenOptions},
    io::Write,
    sync::{Mutex, OnceLock},
    time::Instant,
};
struct Trace {
    start: Instant,
    file: Mutex<File>,
    #[cfg(windows)]
    qpc: bool,
}
static TRACE: OnceLock<Trace> = OnceLock::new();

pub fn enable_for_fixture() -> std::io::Result<()> {
    if let Some(path) = std::env::var_os("DCC_SKYDIVE_TIMING_PATH") {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let _ = TRACE.set(Trace {
            start: Instant::now(),
            file: Mutex::new(file),
            #[cfg(windows)]
            qpc: std::env::var("DCC_SKYDIVE_TIMING_QPC").as_deref() == Ok("1"),
        });
        mark("launch");
    }
    Ok(())
}
pub fn enabled() -> bool {
    TRACE.get().is_some()
}

/// Offset of the first and last audible 20 ms blocks in a paced test input.
pub fn voiced_range(pcm: &[f32], samples_per_frame: usize) -> Option<(usize, usize)> {
    let mut offsets = pcm
        .chunks(samples_per_frame)
        .enumerate()
        .filter(|(_, frame)| crate::audio_io::rms(frame) >= 0.005)
        .map(|(i, _)| i * samples_per_frame);
    let first = offsets.next()?;
    Some((first, offsets.next_back().unwrap_or(first)))
}

#[cfg(test)]
#[test]
fn voice_offsets_ignore_silence_and_include_a_partial_tail() {
    assert_eq!(voiced_range(&[0.; 6], 2), None);
    assert_eq!(voiced_range(&[0., 0., 0.1, 0., 0., 0.], 2), Some((2, 2)));
    assert_eq!(
        voiced_range(&[0., 0., 0.1, 0., 0., 0., 0.1], 2),
        Some((2, 6))
    );
}

pub fn mark(label: &'static str) {
    if let Some(trace) = TRACE.get()
        && let Ok(mut f) = trace.file.lock()
    {
        let elapsed = trace.start.elapsed().as_millis();
        // Optional shared monotonic clock for the Windows acceptance form.
        // It timestamps its own edit events independently of the driver.
        #[cfg(windows)]
        if trace.qpc {
            let mut ticks = 0i64;
            // SAFETY: the OS writes one counter value to this live i64.
            unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) };
            let _ = writeln!(f, "{elapsed},{label},{ticks}");
            return;
        }
        let _ = writeln!(f, "{elapsed},{label}");
    }
}
