//! Runs speech programs for the island. They only live while it is open.
use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    process::{ChildStdin, Command, Stdio},
    thread,
};

#[derive(Debug, PartialEq)]
pub(in crate::wayland) enum Event {
    Level(f32),
    Transcribing,
    /// What was heard so far.
    /// `true` when nothing was said since.
    Partial(String, bool),
    /// The answer can be heard now.
    Playing,
    Text(String),
    Error(String),
    /// The program ended.
    Done,
}

fn parse(line: &str) -> Option<Event> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    if let Some(level) = value["level"].as_f64() {
        return Some(Event::Level(level as f32));
    }
    if let Some(text) = value["partial"].as_str() {
        return Some(Event::Partial(text.to_owned(), value["pause"] == true));
    }
    if value["speaking"] == true {
        return Some(Event::Playing);
    }
    for (name, event) in [
        ("text", Event::Text as fn(String) -> Event),
        ("error", Event::Error),
    ] {
        if let Some(text) = value[name].as_str() {
            return Some(event(text.to_owned()));
        }
    }
    (value["transcribing"] == true).then_some(Event::Transcribing)
}

/// Dropping this closes the program's input, which makes it stop at once.
struct Program {
    id: u64,
    input: ChildStdin,
}

pub(super) struct Voice {
    tx: Sender<(u64, Event)>,
    next: u64,
    listening: Option<Program>,
    speaking: Option<Program>,
    /// The voice for an answer that arrived while the island was closed. It waits for `play`.
    held: Option<(u64, Program)>,
    /// The answer that is being read.
    subject: Option<u64>,
    /// Whether the answer is audible, not just being prepared.
    playing: bool,
    pub mic: bool,
    pub muted: bool,
    pub transcribing: bool,
    pub level: f32,
}

impl Voice {
    pub fn new(tx: Sender<(u64, Event)>) -> Self {
        Self {
            tx,
            next: 0,
            listening: None,
            speaking: None,
            held: None,
            subject: None,
            playing: false,
            // The microphone always starts off after login.
            mic: false,
            muted: crate::dynamic_island::muted(),
            transcribing: false,
            level: 0.,
        }
    }

    fn start(&mut self, command: &[&str]) -> Option<Program> {
        self.next += 1;
        let id = self.next;
        let child = Command::new(program())
            .args(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            let _ = self.tx.send((
                id,
                Event::Error("Install or update ferron-ai to use voice.".into()),
            ));
            return None;
        };
        let input = child.stdin.take()?;
        let output = child.stdout.take()?;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let mut answered = false;
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Some(event) = parse(&line) {
                    answered |= matches!(event, Event::Error(_) | Event::Text(_));
                    let _ = tx.send((id, event));
                }
            }
            let ok = child.wait().is_ok_and(|status| status.success());
            if !ok && !answered {
                let _ = tx.send((id, Event::Error("Update ferron-ai to use voice.".into())));
            }
            let _ = tx.send((id, Event::Done));
        });
        Some(Program { id, input })
    }

    pub fn listen(&mut self) {
        if self.listening.is_none() {
            self.transcribing = false;
            self.listening = self.start(&["listen"]);
        }
    }

    fn start_voice(&mut self, text: &str, command: &[&str]) -> Option<Program> {
        if text.trim().is_empty() {
            return None;
        }
        let mut program = self.start(command)?;
        let mut line = serde_json::to_string(text).ok()?;
        line.push('\n');
        program.input.write_all(line.as_bytes()).ok()?;
        Some(program)
    }

    /// Reads a new answer aloud unless the volume is muted.
    pub fn announce(&mut self, id: u64, text: &str) {
        self.silence();
        if !self.muted {
            self.speak(id, text);
        }
    }

    /// Loads the voice for an answer without playing it.
    pub fn prepare(&mut self, id: u64, text: &str) {
        self.silence();
        if !self.muted {
            self.held = self
                .start_voice(text, &["speak", "--hold"])
                .map(|program| (id, program));
        }
    }

    /// Reads an answer because the user asked for it, even if the volume is muted.
    pub fn speak(&mut self, id: u64, text: &str) {
        self.stop_speaking();
        let held = self
            .held
            .take()
            .filter(|(held, _)| *held == id)
            .map(|(_, program)| program);
        self.speaking = held
            .and_then(|mut program| {
                program
                    .input
                    .write_all(b"play\n")
                    .is_ok()
                    .then_some(program)
            })
            .or_else(|| self.start_voice(text, &["speak"]));
        self.subject = self.speaking.is_some().then_some(id);
    }

    /// Stops the voice and forgets a prepared one.
    pub fn silence(&mut self) {
        self.stop_speaking();
        self.held = None;
    }

    pub fn speaking(&self) -> bool {
        self.speaking.is_some()
    }

    pub fn subject(&self) -> Option<u64> {
        self.subject
    }

    /// Sends what was said so far without waiting for a pause.
    pub fn finish_listening(&mut self) {
        if let Some(program) = self.listening.as_mut() {
            let _ = program.input.write_all(b"\n");
        }
    }

    pub fn stop_listening(&mut self) {
        self.listening = None;
        self.transcribing = false;
        self.level = 0.;
    }

    /// Ends the sentence unless more words follow.
    pub fn command_complete(&mut self) {
        if let Some(program) = self.listening.as_mut() {
            let _ = program.input.write_all(b"complete\n");
        }
    }

    pub fn stop_speaking(&mut self) {
        self.playing = false;
        self.speaking = None;
        self.subject = None;
    }

    pub fn listening(&self) -> bool {
        self.listening.is_some()
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    pub fn is_from_speech(&self, id: u64) -> bool {
        self.speaking.as_ref().is_some_and(|p| p.id == id)
    }

    /// Returns the event if it came from a program that is still wanted.
    pub fn accept(&mut self, id: u64, event: Event) -> Option<Event> {
        let listening = self.listening.as_ref().is_some_and(|p| p.id == id);
        let speaking = self.speaking.as_ref().is_some_and(|p| p.id == id);
        if self.held.as_ref().is_some_and(|(_, p)| p.id == id) {
            // Nobody asked to hear it yet, so a failure can wait for the next try.
            if matches!(event, Event::Error(_) | Event::Done) {
                self.held = None;
            }
            return None;
        }
        // A program that could not start was never stored.
        let failed = id == self.next && matches!(event, Event::Error(_));
        if !listening && !speaking && !failed {
            return None;
        }
        match &event {
            Event::Level(level) => self.level = *level,
            Event::Transcribing => {
                self.transcribing = true;
                self.level = 0.;
            }
            Event::Text(_) | Event::Done if listening => self.stop_listening(),
            Event::Done => self.stop_speaking(),
            Event::Error(_) => {
                if speaking {
                    self.stop_speaking();
                } else {
                    self.stop_listening();
                }
            }
            Event::Playing => self.playing = true,
            Event::Partial(..) | Event::Text(_) => {}
        }
        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_events() {
        assert_eq!(parse(r#"{"level":0.5}"#), Some(Event::Level(0.5)));
        assert_eq!(parse(r#"{"transcribing":true}"#), Some(Event::Transcribing));
        assert_eq!(
            parse(r#"{"partial":"open"}"#),
            Some(Event::Partial("open".into(), false))
        );
        assert_eq!(
            parse(r#"{"partial":"a","pause":true}"#),
            Some(Event::Partial("a".into(), true))
        );
        assert_eq!(parse(r#"{"speaking":true}"#), Some(Event::Playing));
        assert_eq!(
            parse(r#"{"text":"open firefox"}"#),
            Some(Event::Text("open firefox".into()))
        );
        assert_eq!(
            parse(r#"{"after":3,"error":"No"}"#),
            Some(Event::Error("No".into()))
        );
        for other in [r#"{"done":true}"#, "help text", ""] {
            assert_eq!(parse(other), None);
        }
    }

    #[test]
    fn muted_or_stopped_voices_stay_silent() {
        let (tx, _rx) = channel::channel();
        let mut voice = Voice::new(tx);
        voice.muted = true;
        voice.announce(1, "Hello");
        voice.prepare(1, "Hello");
        assert!(voice.held.is_none() && voice.subject().is_none());
        assert!(
            voice.speaking.is_none() && voice.next == 0,
            "muted answers must not start a program"
        );
        // Late results of a stopped program are dropped.
        voice.next = 4;
        assert_eq!(voice.accept(3, Event::Text("late".into())), None);
        assert_eq!(voice.accept(4, Event::Text("late".into())), None);
    }
}
