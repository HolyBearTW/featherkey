//! The 中／英 indicator again on the first key typed after the document changes or after 30 s
//! without a key, as upstream's Windows build does since v1.1.0 (BopoMola #269). The indicator
//! setting and the privacy pause (password and private scopes) suppress it.
use super::service::Data;
use std::{rc::Rc,time::{Duration,Instant}};
use windows::Win32::{Foundation::{LPARAM,WPARAM},UI::TextServices::ITfContext};
const IDLE: Duration = Duration::from_secs(30);
/// Pressing only a modifier is not typing.
const MODIFIERS: [usize; 11] = [16,17,18,91,92,160,161,162,163,164,165];
#[derive(Default)]
pub(super) struct Cue { typed: Option<Instant>, moved: bool }
impl Cue {
    /// The indicator was just shown (a switch or a cue): the next key is not a first key.
    pub(super) fn shown(&mut self, now: Instant) { self.typed = Some(now); self.moved = false; }
    /// Records a key at `now`; true when it is the first one after a document change or a pause.
    fn take(&mut self, now: Instant) -> bool {
        let due = self.moved || self.typed.is_some_and(|t| now.saturating_duration_since(t) >= IDLE);
        self.typed = Some(now);
        self.moved = false;
        due
    }
}
impl Data {
    pub(super) fn cue_document_change(&self) { self.mode_cue.borrow_mut().moved = true; }
    /// Called once per key: from the key test when the key passes to the app, else after the key is handled
    /// (handling hides the indicator first).
    pub(super) fn cue_mode(self: &Rc<Self>, context: Option<&ITfContext>, key: WPARAM, flags: LPARAM) {
        if flags.0 & (1 << 30) != 0 || MODIFIERS.contains(&key.0) || !self.mode_cue.borrow_mut().take(Instant::now()) { return; }
        if !self.state.borrow().engine.privacy_allowed() { return; }
        if let Err(error) = self.notify_mode(context.cloned(), self.chinese()) {
            super::trace(format_args!("mode cue: {error}"));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_key_after_a_document_change_or_a_pause_is_due_once() {
        let start = Instant::now();
        let mut cue = Cue::default();
        assert!(!cue.take(start), "the first key of a session waits for a document change");
        assert!(!cue.take(start + Duration::from_secs(29)));
        assert!(cue.take(start + Duration::from_secs(59)), "30 s after the last key");
        assert!(!cue.take(start + Duration::from_secs(60)));
        cue.moved = true;
        assert!(cue.take(start + Duration::from_secs(61)), "first key in the new document");
        assert!(!cue.take(start + Duration::from_secs(62)));
    }
}
