//! Windows Japanese IME input compatibility guard for `egui` / `eframe`.
//!
//! On Windows (`winit` + `egui`), pressing `Enter`, `Tab`, `Backspace`, `Escape`,
//! `Space`, or arrow keys while an IME composition/candidate window is active
//! often leaks raw `Event::Key` events into `egui` alongside `Event::Ime(...)`
//! (either in the same frame or 1-2 frames later). That causes:
//! - Extra newlines when confirming kanji conversion with `Enter`
//! - Focus jumping out of the `TextEdit` when pressing `Tab` for predictive candidates
//! - Cursor movement / accidental deletions while navigating IME candidates
//!
//! `ImeInputGuard` runs inside `eframe::App::raw_input_hook` to filter leaked key
//! events before `egui` widgets process them, while leaving all `Event::Ime`
//! payloads intact.

use std::time::{Duration, Instant};

use eframe::egui::{self, Event, ImeEvent, Key, RawInput};

/// Grace period after IME commit/end to swallow trailing OS-leaked `Enter`/`Escape`/`Tab`
/// events that Windows TSF can deliver 1-2 frames after `ImeEvent::Commit`.
const POST_COMMIT_GRACE: Duration = Duration::from_millis(80);

/// Stable `egui::Id` for the center chat composer `TextEdit`.
pub fn chat_composer_id() -> egui::Id {
    egui::Id::new("biscui_chat_composer_input")
}

/// Stateful IME event filter invoked from `eframe::App::raw_input_hook`.
#[derive(Debug, Default)]
pub struct ImeInputGuard {
    composing: bool,
    last_end_at: Option<Instant>,
}

impl ImeInputGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns true while an IME preedit string is currently active.
    pub fn is_composing(&self) -> bool {
        self.composing
    }

    /// Filter `raw_input.events` in-place before `egui` consumes them.
    ///
    /// When `chat_composer_focused` is true, plain `Tab` key events are also
    /// suppressed so Windows IME post-commit predictive candidate selection
    /// (`確定後の予測変換`) never shifts focus out of the chat input box.
    pub fn filter_raw_input(
        &mut self,
        raw_input: &mut RawInput,
        chat_composer_focused: bool,
        now: Instant,
    ) {
        let was_composing = self.composing;
        let mut had_nonempty_preedit = false;
        let mut had_commit_or_end = false;

        for event in &raw_input.events {
            match event {
                Event::Ime(ImeEvent::Preedit(text)) => {
                    if !text.is_empty() {
                        had_nonempty_preedit = true;
                        self.composing = true;
                    } else {
                        if self.composing || had_nonempty_preedit {
                            had_commit_or_end = true;
                        }
                        self.composing = false;
                    }
                }
                Event::Ime(ImeEvent::Commit(_)) => {
                    had_commit_or_end = true;
                    self.composing = false;
                }
                Event::Ime(ImeEvent::Disabled) => {
                    if self.composing {
                        had_commit_or_end = true;
                    }
                    self.composing = false;
                }
                Event::WindowFocused(false) => {
                    self.composing = false;
                }
                _ => {}
            }
        }

        if had_commit_or_end {
            self.last_end_at = Some(now);
        }

        let in_composition =
            was_composing || self.composing || had_nonempty_preedit || had_commit_or_end;
        let in_post_commit_grace = self
            .last_end_at
            .map(|t| now.saturating_duration_since(t) <= POST_COMMIT_GRACE)
            .unwrap_or(false);

        if !in_composition && !in_post_commit_grace && !chat_composer_focused {
            return;
        }

        raw_input.events.retain(|event| match event {
            Event::Key { key, modifiers, .. } => {
                if in_composition && is_ime_navigation_key(*key) {
                    return false;
                }
                if in_post_commit_grace
                    && !modifiers.ctrl
                    && !modifiers.alt
                    && matches!(
                        key,
                        Key::Enter | Key::Tab | Key::Escape | Key::Backspace
                    )
                {
                    return false;
                }
                // In the chat composer, never let plain Tab (or Shift+Tab) yank focus away
                // or insert raw tabs — Windows IME uses Tab for predictive candidates even
                // after a word has just been committed.
                if chat_composer_focused
                    && *key == Key::Tab
                    && !modifiers.ctrl
                    && !modifiers.alt
                {
                    return false;
                }
                true
            }
            Event::Text(text) => {
                if in_composition && matches!(text.as_str(), "\t" | "\r" | "\n") {
                    return false;
                }
                if chat_composer_focused && text == "\t" {
                    return false;
                }
                true
            }
            _ => true,
        });
    }
}

fn is_ime_navigation_key(key: Key) -> bool {
    matches!(
        key,
        Key::Enter
            | Key::Tab
            | Key::Space
            | Key::Backspace
            | Key::Delete
            | Key::Escape
            | Key::ArrowUp
            | Key::ArrowDown
            | Key::ArrowLeft
            | Key::ArrowRight
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Modifiers;

    fn key_event(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn suppresses_leaked_enter_and_tab_during_and_right_after_ime_composition() {
        let mut guard = ImeInputGuard::new();
        let t0 = Instant::now();

        // 1) Start composition: Preedit("あ") + Tab for predictive candidate
        let mut raw = RawInput {
            events: vec![
                Event::Ime(ImeEvent::Preedit("あ".into())),
                key_event(Key::Tab, Modifiers::NONE),
                key_event(Key::ArrowDown, Modifiers::NONE),
            ],
            ..Default::default()
        };
        guard.filter_raw_input(&mut raw, true, t0);
        assert!(guard.is_composing());
        assert_eq!(raw.events.len(), 1);
        assert!(matches!(raw.events[0], Event::Ime(ImeEvent::Preedit(_))));

        // 2) Next frame while still composing (no IME event in this frame): Tab & Enter suppressed
        let mut raw2 = RawInput {
            events: vec![
                key_event(Key::Tab, Modifiers::NONE),
                key_event(Key::Enter, Modifiers::NONE),
            ],
            ..Default::default()
        };
        guard.filter_raw_input(&mut raw2, true, t0 + Duration::from_millis(20));
        assert!(raw2.events.is_empty());

        // 3) Commit + same-frame leaked Enter: Commit preserved, Enter dropped
        let mut raw3 = RawInput {
            events: vec![
                Event::Ime(ImeEvent::Commit("明日".into())),
                Event::Ime(ImeEvent::Preedit(String::new())),
                key_event(Key::Enter, Modifiers::NONE),
            ],
            ..Default::default()
        };
        guard.filter_raw_input(&mut raw3, true, t0 + Duration::from_millis(40));
        assert!(!guard.is_composing());
        assert_eq!(raw3.events.len(), 2);
        assert!(matches!(
            raw3.events[0],
            Event::Ime(ImeEvent::Commit(ref s)) if s == "明日"
        ));

        // 4) Trailing Enter arriving 15ms later (next frame on Windows TSF): dropped
        let mut raw4 = RawInput {
            events: vec![key_event(Key::Enter, Modifiers::NONE)],
            ..Default::default()
        };
        guard.filter_raw_input(&mut raw4, true, t0 + Duration::from_millis(55));
        assert!(raw4.events.is_empty());

        // 5) Deliberate Enter 200ms later: passes through for normal newline
        let mut raw5 = RawInput {
            events: vec![key_event(Key::Enter, Modifiers::NONE)],
            ..Default::default()
        };
        guard.filter_raw_input(&mut raw5, true, t0 + Duration::from_millis(240));
        assert_eq!(raw5.events.len(), 1);
        assert!(matches!(raw5.events[0], Event::Key { key: Key::Enter, .. }));
    }

    #[test]
    fn suppresses_plain_tab_in_chat_composer_even_after_commit_for_predictions() {
        let mut guard = ImeInputGuard::new();
        let t0 = Instant::now();

        // Focused in chat composer: Tab is suppressed so focus never jumps away
        let mut raw_chat = RawInput {
            events: vec![key_event(Key::Tab, Modifiers::NONE)],
            ..Default::default()
        };
        guard.filter_raw_input(&mut raw_chat, true, t0);
        assert!(raw_chat.events.is_empty());

        // Outside chat composer (not composing): normal Tab still works
        let mut raw_other = RawInput {
            events: vec![key_event(Key::Tab, Modifiers::NONE)],
            ..Default::default()
        };
        guard.filter_raw_input(&mut raw_other, false, t0);
        assert_eq!(raw_other.events.len(), 1);
    }

    #[test]
    fn window_focus_loss_resets_composing_state() {
        let mut guard = ImeInputGuard::new();
        let t0 = Instant::now();

        let mut raw1 = RawInput {
            events: vec![Event::Ime(ImeEvent::Preedit("に".into()))],
            ..Default::default()
        };
        guard.filter_raw_input(&mut raw1, false, t0);
        assert!(guard.is_composing());

        let mut raw2 = RawInput {
            events: vec![Event::WindowFocused(false)],
            ..Default::default()
        };
        guard.filter_raw_input(&mut raw2, false, t0 + Duration::from_millis(10));
        assert!(!guard.is_composing());
    }
}
