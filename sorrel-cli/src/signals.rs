//! Requests to end this process while it runs a job. The job does not get them,
//! because it is in a process group of its own.

#[cfg(unix)]
pub use unix::Signals;

/// How many requests came while this exists. Without signals there are none, and
/// a request ends the process at once.
#[cfg(not(unix))]
pub struct Signals;

#[cfg(not(unix))]
impl Signals {
    pub fn expect() -> std::io::Result<Self> {
        Ok(Self)
    }

    pub fn none() -> Self {
        Self
    }

    pub fn count(&self) -> usize {
        0
    }
}

#[cfg(unix)]
mod unix {
    use signal_hook::{
        consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM},
        iterator, low_level,
    };
    use std::{
        io,
        process::{Command, Stdio},
        sync::{Mutex, MutexGuard, PoisonError},
        thread,
        time::Duration,
    };

    /// How long after the second request a job may take to be killed and written
    /// down. Killing it takes a second at most.
    const PATIENCE: Duration = Duration::from_secs(5);

    struct State {
        listening: bool,
        /// How many [`Signals`] there are.
        waiting: usize,
        /// Requests since there was none.
        count: usize,
        /// How often there was none.
        round: usize,
    }

    static STATE: Mutex<State> = Mutex::new(State {
        listening: false,
        waiting: 0,
        count: 0,
        round: 0,
    });

    fn state() -> MutexGuard<'static, State> {
        STATE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many requests came while this exists. Without one, signals do what
    /// they usually do.
    pub struct Signals {
        counts: bool,
    }

    impl Signals {
        pub fn expect() -> io::Result<Self> {
            let mut state = state();
            if !state.listening {
                listen()?;
                state.listening = true;
            }
            if state.waiting == 0 {
                state.count = 0;
                state.round += 1;
            }
            state.waiting += 1;
            Ok(Self { counts: true })
        }

        pub fn none() -> Self {
            Self { counts: false }
        }

        pub fn count(&self) -> usize {
            if self.counts {
                state().count
            } else {
                0
            }
        }
    }

    impl Drop for Signals {
        fn drop(&mut self) {
            if self.counts {
                state().waiting -= 1;
            }
        }
    }

    /// Handlers cannot be removed again, so there is one listener for good.
    fn listen() -> io::Result<()> {
        let mut wanted = vec![SIGINT, SIGQUIT, SIGTERM];
        if !hangup_is_ignored() {
            wanted.push(SIGHUP);
        }
        let mut signals = iterator::Signals::new(wanted)?;
        thread::Builder::new().spawn(move || {
            for signal in signals.forever() {
                let mut state = state();
                state.count += 1;
                let (waiting, count, round) = (state.waiting, state.count, state.round);
                drop(state);
                if waiting == 0 {
                    let _ = low_level::emulate_default_handler(signal);
                } else if count == 2 {
                    thread::spawn(move || {
                        thread::sleep(PATIENCE);
                        // Unless the run has ended and its host goes on.
                        let state = self::state();
                        if state.waiting > 0 && state.round == round {
                            std::process::exit(130);
                        }
                    });
                }
            }
        })?;
        Ok(())
    }

    /// Whether this runs under `nohup`, whose purpose a handler would defeat. A
    /// child inherits that, and survives the signal then.
    fn hangup_is_ignored() -> bool {
        let status = Command::new("sh")
            .args(["-c", "kill -s HUP $$"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        status.is_ok_and(|status| status.success())
    }
}
