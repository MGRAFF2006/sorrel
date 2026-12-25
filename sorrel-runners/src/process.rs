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

    /// Whether it may ever ask for that. Processes are then in groups of their
    /// own, and do not get signals like that of Ctrl-C with the host any more.
    fn can_cancel(&self) -> bool {
        true
    }

    /// Asked while they stop. After `true` they are killed without waiting.
    fn is_impatient(&mut self) -> bool {
        false
    }
}

/// Waits for the end without looking.
pub struct Unobserved;

impl Observer for Unobserved {
    fn output(&mut self, _: OutputStream, _: &str) {}

    fn can_cancel(&self) -> bool {
        false
    }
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
    let (output, cancelled) = run(command, &redactor, &mut Groups::default(), observer)?;
    Ok(Finished {
        status: output.status,
        stdout: redactor.redact(&String::from_utf8_lossy(&output.stdout)),
        stderr: redactor.redact(&String::from_utf8_lossy(&output.stderr)),
        cancelled,
    })
}

/// Like [`Command::output`]. Returns the raw output and whether the process was
/// stopped for the observer, with all in `groups`, which it is added to.
pub(crate) fn run(
    command: &mut Command,
    redactor: &Redactor,
    groups: &mut Groups,
    observer: &mut dyn Observer,
) -> io::Result<(Output, bool)> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if observer.can_cancel() {
        Groups::prepare(command);
    }
    if observer.is_cancelled() {
        groups.end(observer);
        let output = Output {
            status: stopped_status(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        return Ok((output, true));
    }
    let mut child = command.spawn()?;
    if observer.can_cancel() {
        groups.add(&child);
    }
    let (sender, pieces) = mpsc::channel();
    // Not joined: a process that left the group can keep a pipe open for ever.
    read_in_background(child.stdout.take(), OutputStream::Stdout, sender.clone());
    read_in_background(child.stderr.take(), OutputStream::Stderr, sender);

    let mut stdout = Stream::new(OutputStream::Stdout);
    let mut stderr = Stream::new(OutputStream::Stderr);
    let mut asked = Instant::now();
    let mut stopping: Option<Instant> = None;
    let mut killed: Option<Instant> = None;
    let mut ended = None;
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
        if closed {
            if ended.is_none() {
                ended = child.try_wait()?;
            }
            // A last time, for what it leaves running.
            if ended.is_some() && stopping.is_none() && observer.is_cancelled() {
                groups.stop(&mut child);
                stopping = Some(Instant::now());
            }
            match ended {
                // Others may still be cleaning up, or ignore the request.
                Some(status) if stopping.is_none() || !groups.are_alive() => break status,
                _ => thread::sleep(Duration::from_millis(5)),
            }
        }
        match stopping {
            None if asked.elapsed() >= POLL => {
                asked = Instant::now();
                groups.are_alive();
                if observer.is_cancelled() {
                    groups.stop(&mut child);
                    stopping = Some(asked);
                }
            }
            Some(since)
                if killed.is_none() && (since.elapsed() >= GRACE || observer.is_impatient()) =>
            {
                groups.kill(&mut child);
                killed = Some(Instant::now());
            }
            // Something out of reach may still hold the pipes.
            Some(_) if killed.is_some_and(|at| at.elapsed() >= Duration::from_secs(1)) => {
                break match ended {
                    Some(status) => status,
                    None => child.wait()?,
                };
            }
            _ => {}
        }
    };
    // What was read already, unless something out of reach goes on writing.
    let began = Instant::now();
    while let Ok((stream, bytes)) = pieces.try_recv() {
        match stream {
            OutputStream::Stdout => stdout.push(&bytes, redactor, observer),
            OutputStream::Stderr => stderr.push(&bytes, redactor, observer),
        }
        if began.elapsed() >= Duration::from_secs(1) {
            break;
        }
    }
    if stopping.is_some() {
        stdout.hide_unfinished(redactor);
        stderr.hide_unfinished(redactor);
    }
    stdout.finish(redactor, observer);
    stderr.finish(redactor, observer);
    let output = Output {
        status,
        stdout: stdout.all,
        stderr: stderr.all,
    };
    Ok((output, stopping.is_some()))
}

/// Of a process that was not even started. It has no exit code of its own.
fn stopped_status() -> ExitStatus {
    #[cfg(unix)]
    return std::os::unix::process::ExitStatusExt::from_raw(15);
    #[cfg(windows)]
    return std::os::windows::process::ExitStatusExt::from_raw(1);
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

    /// The output of a stopped process can end inside of a text to hide, which is
    /// not recognized then. Call before `finish`.
    fn hide_unfinished(&mut self, redactor: &Redactor) {
        let rest = &self.all[self.taken..];
        let held = [self.held.as_bytes(), rest].concat();
        let begun = redactor.begun(&held);
        if begun == 0 {
            return;
        }
        let mask = redactor.metadata.mask.as_bytes();
        self.all.truncate(self.all.len() - begun);
        self.all.extend_from_slice(mask);
        self.held.clear();
        self.taken = self.all.len();
        let shown = &held[..held.len() - begun];
        self.held.push_str(&String::from_utf8_lossy(shown));
        self.held.push_str(&redactor.metadata.mask);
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

/// The processes of a run. Those of each job are a process group, so signals
/// reach them and nobody else.
#[derive(Default)]
pub(crate) struct Groups {
    #[cfg(unix)]
    ids: Vec<rustix::process::Pid>,
}

#[cfg(unix)]
impl Groups {
    fn prepare(command: &mut Command) {
        std::os::unix::process::CommandExt::process_group(command, 0);
    }

    fn add(&mut self, child: &Child) {
        self.ids.push(rustix::process::Pid::from_child(child));
    }

    fn signal(&self, signal: rustix::process::Signal) {
        for id in &self.ids {
            let _ = rustix::process::kill_process_group(*id, signal);
        }
    }

    fn stop(&mut self, _: &mut Child) {
        self.are_alive();
        self.signal(rustix::process::Signal::TERM);
    }

    fn kill(&mut self, _: &mut Child) {
        self.are_alive();
        self.signal(rustix::process::Signal::KILL);
    }

    /// Whether any process is left. Forgets the groups that are gone, because
    /// their ids can be given to others: call it often.
    fn are_alive(&mut self) -> bool {
        self.ids
            .retain(|id| rustix::process::test_kill_process_group(*id).is_ok());
        !self.ids.is_empty()
    }

    /// Stops what earlier jobs left behind.
    fn end(&mut self, observer: &mut dyn Observer) {
        let began = Instant::now();
        self.are_alive();
        self.signal(rustix::process::Signal::TERM);
        while self.are_alive() && began.elapsed() < GRACE && !observer.is_impatient() {
            thread::sleep(Duration::from_millis(20));
        }
        self.signal(rustix::process::Signal::KILL);
    }
}

#[cfg(not(unix))]
impl Groups {
    fn prepare(_: &mut Command) {}

    fn add(&mut self, _: &Child) {}

    /// They are killed together.
    fn are_alive(&mut self) -> bool {
        false
    }

    fn end(&mut self, _: &mut dyn Observer) {}

    /// There is no way to ask that every program understands.
    fn stop(&mut self, child: &mut Child) {
        self.kill(child);
    }

    fn kill(&mut self, child: &mut Child) {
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

    #[test]
    fn a_hidden_text_is_found_whatever_else_is_hidden() {
        let context = RedactionContext {
            metadata: RedactionMetadata::default(),
            terms: vec![
                "prefix-short-suffix".to_owned(),
                "secret_id".to_owned(),
                "suffix-more".to_owned(),
            ],
        };
        let partly = RedactionContext {
            metadata: RedactionMetadata {
                visible_prefix: 4,
                ..RedactionMetadata::default()
            },
            terms: vec!["4821-extra".to_owned(), "9999-extra".to_owned()],
        };
        let redactor = Redactor::new(partly, vec![("4821".to_owned(), "<id>".to_owned())]);
        let mask = RedactionMetadata::default().mask;
        assert_eq!(
            redactor.redact("4821-extra 9999-extra A_TOKEN=4821-extra"),
            format!("{mask} 9999{mask} A_TOKEN={mask}")
        );

        let marker = "<secret_id>".to_owned();
        let secrets = vec![
            ("short".to_owned(), marker.clone()),
            ("line\n".to_owned(), marker.clone()),
            ("API".to_owned(), marker),
        ];
        let redactor = Redactor::new(context, secrets);
        let text = "prefix-short-suffix short secret_id\nline\nAPI_TOKEN=abcdef\n\
                    prefix-short-suffix-more\n";
        let shown = redactor.redact(text);
        assert_eq!(
            shown,
            format!("{mask} <secret_id> {mask}\n<secret_id>\n<secret_id>_TOKEN={mask}\n{mask}\n")
        );
    }

    /// However output arrives, secrets of several lines are never passed on in
    /// part, and the pieces are what redacting everything at once gives.
    #[test]
    fn pieces_are_redacted_like_the_whole() {
        let secret = "-----BEGIN\nabc\nabd\n-----END-----";
        let context = RedactionContext {
            metadata: RedactionMetadata::default(),
            terms: vec!["plainsecret".to_owned()],
        };
        let redactor = Redactor::new(context, vec![(secret.to_owned(), "<redacted>".to_owned())]);
        let text = format!(
            "a\n-----BEGIN\nabc\nno\nx{secret}\nMY_TOKEN=1234567890\nplainsecret ö\n\
             {secret}{secret}\nMY_TOKEN={secret}\n-----BEGIN\nabc\nlast"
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
        // Wherever a stopped process ends, no part of the secret is shown.
        let begun = "MY_TOKEN=1234567890\nx";
        for end in 1..secret.len() {
            let text = format!("{begun}{}", &secret[..end]);
            for size in 1..text.len() {
                let mut stream = Stream::new(OutputStream::Stdout);
                let mut pieces = Pieces::default();
                for bytes in text.as_bytes().chunks(size) {
                    stream.push(bytes, &redactor, &mut pieces);
                }
                stream.hide_unfinished(&redactor);
                stream.finish(&redactor, &mut pieces);
                let shown = pieces.0.concat();
                assert_eq!(
                    redactor.redact(std::str::from_utf8(&stream.all).unwrap()),
                    shown
                );
                let rest = shown.split_once("\nx").unwrap().1;
                assert_eq!(rest == redactor.metadata.mask, end >= 4, "{shown}");
            }
        }
        // A complete one stays whole, though it ends like it begins.
        for (text, shown) in [
            (secret.to_owned(), "<redacted>".to_owned()),
            (
                format!("{secret}BE"),
                format!("<redacted>{}", redactor.metadata.mask),
            ),
        ] {
            let mut stream = Stream::new(OutputStream::Stdout);
            let mut pieces = Pieces::default();
            stream.push(text.as_bytes(), &redactor, &mut pieces);
            stream.hide_unfinished(&redactor);
            stream.finish(&redactor, &mut pieces);
            assert_eq!(pieces.0.concat(), shown);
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
