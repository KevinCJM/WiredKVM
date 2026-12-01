/// Projection of the shared clipboard engine. It can allow an immediate native paste.
/// Only the engine can authorize replay of a delayed paste.
#[derive(Default)]
pub struct Route {
    pub linked: bool,
    selected: Option<u8>,
    pending_select: Option<(u64, u8)>,
    generation: u64,
    applied: u64,
    stamps: [u64; 2],
    native_mask: u64,
    pub side: u8,
    sequence: u64,
    focus: u64,
    next_id: u64,
    pending: Option<(u64, u64, u64)>, // id, focus generation, local foreground window
}
impl Route {
    pub fn reset(&mut self) {
        let (sequence, focus, next_id, side) = (self.sequence, self.focus, self.next_id, self.side);
        *self = Self {
            sequence,
            focus,
            next_id,
            side,
            ..Self::default()
        };
    }
    pub fn context(&mut self, side: u8) -> String {
        self.side = side;
        self.pending = None;
        self.sequence += 1;
        self.focus += 1;
        format!("CONTEXT {} {} {}", self.sequence, side, self.focus)
    }
    pub fn select(&mut self, cut: bool) -> String {
        self.sequence += 1;
        self.pending = None;
        self.pending_select = Some((self.sequence, self.side));
        format!(
            "SELECT {} {} {} {} {}",
            self.sequence,
            self.side,
            if cut { "cut" } else { "copy" },
            self.stamps[self.side as usize],
            self.focus
        )
    }
    pub fn paste(&mut self, hwnd: u64, revision: u32) -> Option<String> {
        let selected = self.pending_select.map(|p| p.1).or(self.selected);
        if !self.linked
            || selected.is_none()
            || selected == Some(self.side)
            || self.pending_select.is_none() && self.native_mask & (1 << self.side) != 0
        {
            return None;
        }
        self.next_id += 1;
        self.pending = Some((self.next_id, self.focus, hwnd));
        Some(format!(
            "PASTE {} {} {} {} {}",
            self.next_id,
            self.side,
            self.sequence,
            if self.side == 0 { revision } else { 0 },
            self.focus
        ))
    }
    pub fn cancel(&mut self) -> Option<String> {
        self.pending.take().map(|p| format!("CANCEL {}", p.0))
    }
    pub fn projection(&mut self, data: &str) {
        let Ok(v) = data
            .split(',')
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
        else {
            return;
        };
        if v.len() != 9
            || v[0] < self.generation
            || v[1] < self.applied
            || v[1] > self.sequence
            || v[2] > 2
            || v[8] > 3
        {
            return;
        }
        self.generation = v[0];
        self.applied = v[1];
        self.selected = (v[2] < 2).then_some(v[2] as u8);
        self.stamps = [v[3], v[4]];
        self.native_mask = v[8];
        if self.pending_select.is_some_and(|p| p.0 <= v[1]) {
            self.pending_select = None
        }
    }
    pub fn result(&mut self, id: u64, ready: bool, hwnd: u64) -> bool {
        let Some(p) = self.pending else { return false };
        if p.0 != id {
            return false;
        }
        self.pending = None;
        ready && self.linked && self.focus == p.1 && hwnd == p.2
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paste_pins_the_last_observed_input_sequence() {
        let mut r = Route::default();
        r.linked = true;
        r.context(0);
        r.select(false);
        r.context(1);
        assert_eq!(r.paste(41, 0).as_deref(), Some("PASTE 1 1 3 0 2"));
        assert!(r.cancel().is_some());
        r.reset();
        r.linked = true;
        r.context(0);
        r.projection("5,4,1,2,3,0,0,0,0");
        assert_eq!(r.paste(41, 9).as_deref(), Some("PASTE 2 0 4 9 3"));
        assert!(!r.result(1, true, 41));
        assert!(r.result(2, true, 41));
    }
    #[test]
    fn local_first_and_stale_replay() {
        let mut r = Route::default();
        r.linked = true;
        r.context(0);
        r.select(false);
        assert!(r.paste(12, 8).is_none());
        r.context(1);
        assert!(r.paste(12, 8).is_some());
        let id = r.next_id;
        assert!(!r.result(id, true, 13));
        assert!(!r.result(id, true, 12));
        r.paste(12, 8);
        let old = r.next_id;
        r.context(0);
        assert!(!r.result(old, true, 12));
    }
}
