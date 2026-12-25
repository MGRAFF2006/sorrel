//! Runs a process while its host follows the output and can stop it.

use std::{
    io::{self, Read},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use crate::{OutputStream, RedactionMetadata, Redactor};

/// How often the host is asked whether to stop.
const POLL: Duration = Duration::from_millis(100);
/// How long a job may clean up after it was asked to stop.
const GRACE: Duration = Duration::from_secs(5);

/// What the host does with a job while it runs.
pub trait Observer {
    /// Redacted output, in whole lines except at the end of a stream. All pieces
    /// of a stream together are what the result has in the end.
    fn output(&mut self, stream: OutputStream, text: &str);

    /// Asked several times a second. After the first `true` the job and what it
    /// started are asked to stop, and killed if they do not.
    fn is_cancelled(&mut self) -> bool {
        false
    }
}

/// Waits for the end without looking.
pub struct Unobserved;

impl Observer for Unobserved {
    fn output(&mut self, _: OutputStream, _: &str) {}
}

/// Redacted output of a finished process.
#[derive(Debug)]
pub struct Finished {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    /// Whether it was stopped because the host asked for that.
    pub cancelled: bool,
}

/// Runs a command that is no job, such as one of an environment manager, with
/// the redaction that jobs get for inherited variables.
pub fn run_observed(
    command: &mut Command,
    metadata: &RedactionMetadata,
    observer: &mut dyn Observer,
) -> io::Result<Finished> {
    let redactor = Redactor::inherited(metadata);
    let (output, cancelled) = run(command, &redactor, observer)?;
    Ok(Finished {
        status: output.status,
        stdout: redactor.redact(&String::from_utf8_lossy(&output.stdout)),
        stderr: redactor.redact(&String::from_utf8_lossy(&output.stderr)),
        cancelled,
    })
}

/// Like [`Command::output`]. Returns the raw output and whether the process was
/// stopped for the observer.
pub(crate) fn run(
    command: &mut Command,
    redactor: &Redactor,
    observer: &mut dyn Observer,
) -> io::Result<(Output, bool)> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let group = Group::prepare(command);
    let mut child = command.spawn()?;
    let (sender, pieces) = mpsc::channel();
    // Not joined: a process that left the group can keep a pipe open for ever.
    read_in_background(child.stdout.take(), OutputStream::Stdout, sender.clone());
    read_in_background(child.stderr.take(), OutputStream::Stderr, sender);

    let mut stdout = Stream::new(OutputStream::Stdout);
    let mut stderr = Stream::new(OutputStream::Stderr);
    let mut asked = Instant::now();
    let mut stopping: Option<Instant> = None;
    let mut killed = false;
    let status = loop {
        let closed = match pieces.recv_timeout(POLL) {
            Ok((OutputStream::Stdout, bytes)) => {
                stdout.push(&bytes, redactor, observer);
                false
            }
            Ok((OutputStream::Stderr, bytes)) => {
                stderr.push(&bytes, redactor, observer);
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => true,
        };
        // Until then its id cannot belong to another process.
        if closed {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            thread::sleep(Duration::from_millis(5));
        }
        match stopping {
            None if asked.elapsed() >= POLL => {
                asked = Instant::now();
                if observer.is_cancelled() {
                    group.stop(&mut child);
                    stopping = Some(asked);
                }
            }
            Some(since) if !killed && since.elapsed() >= GRACE => {
                group.kill(&mut child);
                killed = true;
            }
            Some(since) if since.elapsed() >= GRACE + Duration::from_secs(1) => {
                break child.wait()?;
            }
            _ => {}
        }
    };
    stdout.finish(redactor, observer);
    stderr.finish(redactor, observer);
    let output = Output {
        status,
        stdout: stdout.all,
        stderr: stderr.all,
    };
    Ok((output, stopping.is_some()))
}

fn read_in_background(
    pipe: Option<impl Read + Send + 'static>,
    stream: OutputStream,
    sender: mpsc::Sender<(OutputStream, Vec<u8>)>,
) {
    let Some(mut pipe) = pipe else { return };
    thread::spawn(move || {
        let mut buffer = [0; 16 * 1024];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    if sender.send((stream, buffer[..count].to_vec())).is_err() {
                        break;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
}

/// Output of one stream that is passed on as soon as it can be redacted.
struct Stream {
    kind: OutputStream,
    all: Vec<u8>,
    /// Whole lines, not passed on yet.
    held: String,
    /// How much of `all` is in `held` or passed on.
    taken: usize,
}

impl Stream {
    fn new(kind: OutputStream) -> Self {
        Self {
            kind,
            all: Vec::new(),
            held: String::new(),
            taken: 0,
        }
    }

    fn push(&mut self, bytes: &[u8], redactor: &Redactor, observer: &mut dyn Observer) {
        self.all.extend_from_slice(bytes);
        let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            return;
        };
        let end = self.all.len() - bytes.len() + end + 1;
        self.take(end);
        let ready = redactor.ready(&self.held);
        self.pass_on(ready, redactor, observer);
    }

    fn finish(&mut self, redactor: &Redactor, observer: &mut dyn Observer) {
        self.take(self.all.len());
        self.pass_on(self.held.len(), redactor, observer);
    }

    fn take(&mut self, end: usize) {
        self.held
            .push_str(&String::from_utf8_lossy(&self.all[self.taken..end]));
        self.taken = end;
    }

    fn pass_on(&mut self, length: usize, redactor: &Redactor, observer: &mut dyn Observer) {
        if length > 0 {
            observer.output(self.kind, &redactor.redact(&self.held[..length]));
            self.held.drain(..length);
        }
    }
}

/// The processes of a job.
#[cfg(unix)]
struct Group {
    /// The job has a group of its own. In a terminal it stays in that of the
    /// host, where it can ask for a password and gets Ctrl-C.
    own: bool,
}

#[cfg(unix)]
impl Group {
    fn prepare(command: &mut Command) -> Self {
        use std::{io::IsTerminal, os::unix::process::CommandExt};
        let own = !io::stdin().is_terminal();
        if own {
            command.process_group(0);
        }
        Self { own }
    }

    fn stop(&self, child: &mut Child) {
        use rustix::process::{Signal, getpgrp, kill_process_group};
        let _ = if self.own {
            kill_process_group(rustix::process::Pid::from_child(child), Signal::TERM)
        } else {
            // What Ctrl-C does. The host expects that.
            kill_process_group(getpgrp(), Signal::INT)
        };
    }

    fn kill(&self, child: &mut Child) {
        use rustix::process::{Pid, Signal, kill_process_group};
        if self.own {
            let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
        } else {
            let _ = child.kill();
        }
    }
}

#[cfg(not(unix))]
struct Group;

#[cfg(not(unix))]
impl Group {
    fn prepare(_: &mut Command) -> Self {
        Self
    }

    /// There is no way to ask that every program understands.
    fn stop(&self, child: &mut Child) {
        self.kill(child);
    }

    fn kill(&self, child: &mut Child) {
        // With everything it started.
        let ended = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !ended.is_ok_and(|status| status.success()) {
            let _ = child.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RedactionContext;

    #[derive(Default)]
    struct Pieces(Vec<String>);

    impl Observer for Pieces {
        fn output(&mut self, _: OutputStream, text: &str) {
            self.0.push(text.to_owned());
        }
    }

    /// However output arrives, secrets of several lines are never passed on in
    /// part, and the pieces are what redacting everything at once gives.
    #[test]
    fn pieces_are_redacted_like_the_whole() {
        let secret = "-----BEGIN\nabc\nabd\n-----END";
        let context = RedactionContext {
            metadata: RedactionMetadata::default(),
            terms: vec!["plainsecret".to_owned()],
        };
        let mut redactor =
            Redactor::new(context, vec![(secret.to_owned(), "<redacted>".to_owned())]);
        redactor.whole.push(secret.to_owned());
        let text = format!(
            "a\n-----BEGIN\nabc\nno\nx{secret}\nMY_TOKEN=1234567890\nplainsecret ö\n\
             {secret}{secret}\n-----BEGIN\nabc\nlast"
        );
        let whole = redactor.redact(&text);
        assert!(!whole.contains("abd") && !whole.contains("plainsecret"));
        for size in 1..text.len() {
            let mut stream = Stream::new(OutputStream::Stdout);
            let mut pieces = Pieces::default();
            for bytes in text.as_bytes().chunks(size) {
                stream.push(bytes, &redactor, &mut pieces);
            }
            assert!(pieces.0.iter().all(|piece| piece.ends_with('\n')));
            stream.finish(&redactor, &mut pieces);
            assert_eq!(pieces.0.concat(), whole, "{size}");
        }
        // What cannot be part of a secret does not wait for the end.
        let mut stream = Stream::new(OutputStream::Stdout);
        let mut pieces = Pieces::default();
        stream.push(b"one\ntwo\n-----BEGIN\nab", &redactor, &mut pieces);
        assert_eq!(pieces.0, ["one\ntwo\n"]);
        stream.push(b"x\n", &redactor, &mut pieces);
        assert_eq!(pieces.0.concat(), "one\ntwo\n-----BEGIN\nabx\n");
    }
}
