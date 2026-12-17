//! Optional wake phrase for continuous voice input.
//!
//! With `DESKDIVE_WAKE_WORD=on`, finished transcripts are ignored until the
//! user says "Hey DeskDive". Commands are then accepted until "Bye DeskDive"
//! (or "Tschüss DeskDive") puts the gate back to sleep. A wake phrase may
//! carry the command itself ("Hey DeskDive, open Safari").
//! `DESKDIVE_WAKE_NAME` replaces the name. Without the variables nothing changes.

const HELLO: &[&str] = &[
    "hey", "hei", "hej", "he", "hi", "hai", "ey", "hallo", "hello", "hell", "ok", "okay",
];
const BYE: &[&str] = &[
    "tschüss", "tschüß", "tschüs", "tschuess", "tschues", "tschuss", "tschus", "tschau", "ciao",
    "bye", "goodbye", "baba",
];

#[derive(Debug, Default)]
pub(super) struct WakeGate {
    enabled: bool,
    awake: bool,
    name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Heard {
    /// Pass this text on as a command.
    Command(String),
    /// The wake phrase alone: now listening for commands.
    Woke,
    /// The goodbye phrase: back to sleep.
    Slept,
    /// Asleep and no wake phrase: drop the transcript.
    Ignored,
}

impl WakeGate {
    pub(super) fn from_env() -> Self {
        let on = std::env::var("DESKDIVE_WAKE_WORD")
            .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "on" | "true" | "ja"))
            .unwrap_or(false);
        let name = std::env::var("DESKDIVE_WAKE_NAME").unwrap_or_default();
        Self::new(on, &name)
    }

    pub(super) fn new(enabled: bool, name: &str) -> Self {
        let name = fold(&normalize(name));
        let name = if name.is_empty() {
            fold("deskdive")
        } else {
            name
        };
        Self {
            enabled,
            awake: false,
            name,
        }
    }

    pub(super) fn sleeping(&self) -> bool {
        self.enabled && !self.awake
    }

    pub(super) fn hear(&mut self, text: &str) -> Heard {
        if !self.enabled {
            return Heard::Command(text.to_string());
        }
        let tokens: Vec<&str> = text.split_whitespace().collect();
        let words: Vec<String> = tokens.iter().map(|t| normalize(t)).collect();
        if find_phrase(&words, BYE, &self.name).is_some() {
            self.awake = false;
            return Heard::Slept;
        }
        if let Some(end) = find_phrase(&words, HELLO, &self.name) {
            self.awake = true;
            let rest = tokens[end..].join(" ");
            let rest = rest
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .trim();
            return if rest.is_empty() {
                Heard::Woke
            } else {
                Heard::Command(rest.to_string())
            };
        }
        if self.awake {
            Heard::Command(text.to_string())
        } else {
            Heard::Ignored
        }
    }
}

fn normalize(token: &str) -> String {
    token
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Fold spellings of the same sound to one form, so a transcript such as
/// "Kai Deif" or "Skaidaiv" still matches the name "Skydive".
fn fold(word: &str) -> String {
    let mut w = word
        .replace("sch", "s")
        .replace("ey", "ai")
        .replace("ei", "ai")
        .replace('y', "ai")
        .replace('c', "k")
        .replace(['v', 'w'], "f");
    while w.ends_with('e') || w.ends_with('r') {
        w.pop();
    }
    match w.strip_prefix('s') {
        Some(rest) if rest.chars().count() >= 4 => rest.to_string(),
        _ => w,
    }
}

/// One edit of tolerance, two for longer names.
fn is_name(word: &str, name: &str) -> bool {
    let w = fold(word);
    let allowed = if name.chars().count() >= 7 { 2 } else { 1 };
    w.chars().count().abs_diff(name.chars().count()) <= allowed && distance(&w, name) <= allowed
}

fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// Index just past the name, if a greeting is directly followed by it.
fn find_phrase(words: &[String], greetings: &[&str], name: &str) -> Option<usize> {
    for i in 0..words.len() {
        if !greetings.contains(&words[i].as_str()) {
            continue;
        }
        let Some(one) = words.get(i + 1) else {
            continue;
        };
        if is_name(one, name) {
            return Some(i + 2);
        }
        if let Some(two) = words.get(i + 2)
            && is_name(&format!("{one}{two}"), name)
        {
            return Some(i + 3);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate() -> WakeGate {
        WakeGate::new(true, "Skydive")
    }

    #[test]
    fn disabled_gate_passes_everything() {
        let mut g = WakeGate::new(false, "");
        assert_eq!(
            g.hear("öffne Safari"),
            Heard::Command("öffne Safari".into())
        );
        assert!(!g.sleeping());
    }

    #[test]
    fn asleep_ignores_plain_speech() {
        let mut g = gate();
        assert!(g.sleeping());
        assert_eq!(g.hear("Schick die Nachricht an alle."), Heard::Ignored);
        assert!(g.sleeping());
    }

    #[test]
    fn wake_phrase_alone_wakes() {
        let mut g = gate();
        assert_eq!(g.hear("Hey Skydive!"), Heard::Woke);
        assert!(!g.sleeping());
        assert_eq!(
            g.hear("Öffne Safari."),
            Heard::Command("Öffne Safari.".into())
        );
    }

    #[test]
    fn wake_phrase_with_command_strips_the_phrase() {
        let mut g = gate();
        assert_eq!(
            g.hear("Hey, Skydive, kreise die Uhr ein."),
            Heard::Command("kreise die Uhr ein.".into())
        );
        assert_eq!(
            g.hear("Hey Sky Dive öffne Mail"),
            Heard::Command("öffne Mail".into())
        );
    }

    #[test]
    fn whisper_spellings_are_recognised() {
        for t in [
            "Hey Skydeif.",
            "Hei Skaidaiv",
            "Hallo Skydiver",
            "Okay, Skydive.",
        ] {
            let mut g = gate();
            assert_eq!(g.hear(t), Heard::Woke, "{t}");
        }
    }

    #[test]
    fn goodbye_puts_it_to_sleep() {
        let mut g = gate();
        g.hear("Hey Skydive");
        assert_eq!(g.hear("Tschüss Skydive."), Heard::Slept);
        assert!(g.sleeping());
        assert_eq!(g.hear("Öffne Safari."), Heard::Ignored);
        g.hear("Hey Skydive");
        assert_eq!(g.hear("Ciao, Sky Dive!"), Heard::Slept);
        g.hear("Hey Skydive");
        assert_eq!(g.hear("Tschüss Kai Deif."), Heard::Slept);
        g.hear("Hey Skydive");
        assert_eq!(g.hear("Tschüß Skydive."), Heard::Slept);
    }

    #[test]
    fn default_name_is_deskdive() {
        let mut g = WakeGate::new(true, "");
        assert_eq!(g.hear("Hey Skydive"), Heard::Ignored);
        assert_eq!(
            g.hear("Hey DeskDive, open Safari."),
            Heard::Command("open Safari.".into())
        );
        assert_eq!(g.hear("Bye Desk Dive."), Heard::Slept);
        assert_eq!(g.hear("Hello Desktive"), Heard::Woke);
    }

    #[test]
    fn name_without_greeting_or_other_words_do_not_wake() {
        let mut g = gate();
        assert_eq!(
            g.hear("Skydive ist ein Programm von OpenAI."),
            Heard::Ignored
        );
        assert_eq!(g.hear("Hey, wie geht es dir?"), Heard::Ignored);
        assert_eq!(g.hear("Hey Skype, ruf an"), Heard::Ignored);
        assert_eq!(g.hear("Hallo Kai, wie geht es?"), Heard::Ignored);
        assert_eq!(g.hear("Hey Daniel, schau mal."), Heard::Ignored);
        assert!(g.sleeping());
    }
}
