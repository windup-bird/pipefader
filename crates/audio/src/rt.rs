//! Real-time scheduling for the thread that renders blocks.
//!
//! The producer thread is the one place the engine can be *late*: if it does not refill a ring before
//! the device's next callback, that callback is padded with silence. Buffering against that is what
//! forces the ring to be deep, and a deep ring is the latency a listener pays for. Asking the OS to
//! treat the thread as audio removes most of the jitter, which is what lets the water level be a few
//! blocks instead of a whole ring.
//!
//! Best effort by design. A machine that refuses — an unprivileged Linux user without
//! `RLIMIT_RTPRIO`, a session with no MMCSS service — keeps working at ordinary priority, needs a
//! deeper ring, and is told so once in the log. There is no retry and no escalation: this runs on the
//! thread's startup path and has to be cheap.

/// What the OS granted. Dropping it hands the priority back, so the caller keeps it alive for
/// exactly as long as the thread it was granted to.
pub struct Priority {
    label: &'static str,
    #[cfg(windows)]
    mmcss: Option<windows::Win32::Foundation::HANDLE>,
}

impl Priority {
    /// What to say in the log line (`MMCSS 'Pro Audio'`, `SCHED_FIFO`).
    pub fn label(&self) -> &'static str {
        self.label
    }
}

#[cfg(windows)]
impl Drop for Priority {
    fn drop(&mut self) {
        if let Some(handle) = self.mmcss.take() {
            // Ignored: this runs when the thread is already leaving, and there is nothing useful to
            // do with a refusal.
            // SAFETY: the handle came from `AvSetMmThreadCharacteristicsW` and is reverted once.
            unsafe {
                let _ = windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(handle);
            }
        }
    }
}

/// Promotes the calling thread, or explains why it could not be.
#[cfg(windows)]
pub fn promote_current_thread() -> Result<Priority, String> {
    use windows::core::w;
    use windows::Win32::System::Threading::{
        AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority, GetCurrentThread, SetThreadPriority,
        AVRT_PRIORITY_CRITICAL, THREAD_PRIORITY_TIME_CRITICAL,
    };

    // SAFETY: both calls only change the priority of the calling thread; the task name outlives the
    // call and the handle is kept alive by the returned `Priority`.
    unsafe {
        let mut task = 0u32;
        // "Pro Audio" is the MMCSS class audio software is meant to use: a reserved share of the CPU
        // and an exemption from the scheduler's fairness rules, which is exactly the wake-up
        // reliability a block-sized ring needs.
        match AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) {
            Ok(handle) => {
                // The task has levels of its own; critical is the one for "this must not be late".
                let _ = AvSetMmThreadPriority(handle, AVRT_PRIORITY_CRITICAL);
                Ok(Priority {
                    label: "MMCSS 'Pro Audio'",
                    mmcss: Some(handle),
                })
            }
            // No MMCSS (a session without the audio service): the harshest plain priority Windows
            // gives an ordinary thread still beats the default. cpal already does this much for the
            // callback on this platform, so the producer matching it is the floor, not a win.
            Err(err) => match SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) {
                Ok(()) => Ok(Priority {
                    label: "time-critical",
                    mmcss: None,
                }),
                Err(_) => Err(format!("MMCSS refused it ({err}) and so did SetThreadPriority")),
            },
        }
    }
}

/// Promotes the calling thread, or explains why it could not be.
#[cfg(unix)]
pub fn promote_current_thread() -> Result<Priority, String> {
    let param = libc::sched_param {
        sched_priority: RT_PRIORITY,
    };
    // SAFETY: a plain value is passed and the call only sets the calling thread's policy.
    let rc = unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param) };
    if rc == 0 {
        return Ok(Priority {
            label: "SCHED_FIFO",
        });
    }
    let reason = std::io::Error::from_raw_os_error(rc);
    Err(format!(
        "{reason} (give the user an RT limit, or run `chrt -f 80 pipefader`)"
    ))
}

/// Priority inside `SCHED_FIFO`: above every ordinary thread, below the kernel's own audio work.
#[cfg(unix)]
const RT_PRIORITY: i32 = 80;

/// Promotes the calling thread, or explains why it could not be.
#[cfg(not(any(windows, unix)))]
pub fn promote_current_thread() -> Result<Priority, String> {
    Err("this platform has no real-time scheduling here yet".to_owned())
}

#[cfg(test)]
mod tests {
    /// Promoting is best effort, but it must never panic and a refusal must be explainable: the
    /// caller runs it on the audio thread's startup path, where a panic would take the engine down
    /// on a machine that merely declined.
    #[test]
    fn promotion_is_best_effort_and_reports_what_it_got() {
        std::thread::spawn(|| match super::promote_current_thread() {
            Ok(priority) => assert!(!priority.label().is_empty()),
            Err(reason) => assert!(!reason.is_empty(), "a refusal has to say something"),
        })
        .join()
        .expect("the probe thread must not panic");
    }
}
