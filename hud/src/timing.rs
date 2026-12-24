//! Optional fixture-only timestamps. No task, transcript, audio, handle, URL,
//! model output, or credentials are written. Cannot overwrite an existing file.
use std::{
    fs::{File, OpenOptions},
    io::Write,
    sync::{Mutex, OnceLock},
    time::Instant,
};
static TRACE: OnceLock<(Instant, Mutex<File>)> = OnceLock::new();

pub fn enable_for_fixture() -> std::io::Result<()> {
    if let Some(path) = std::env::var_os("DCC_BUDDY_TIMING_PATH") {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let _ = TRACE.set((Instant::now(), Mutex::new(file)));
        mark("launch");
    }
    Ok(())
}
pub fn enabled() -> bool {
    TRACE.get().is_some()
}
pub fn mark(label: &'static str) {
    if let Some((start, lock)) = TRACE.get()
        && let Ok(mut f) = lock.lock()
    {
        let _ = writeln!(f, "{},{}", start.elapsed().as_millis(), label);
    }
}
