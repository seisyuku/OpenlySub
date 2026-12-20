use std::time::{Duration, Instant};

pub const GRACE: Duration = Duration::from_millis(1500);

#[derive(Default, Clone, Copy)]
pub struct Visibility {
    pub visible: bool,
    pub preview: bool,
    restore: bool,
    pending: Option<(u64, Instant)>,
}

pub enum Intent {
    Start,
    Manual(Option<bool>),
    Preview(bool, bool),
    Expire(u64, Instant),
}

impl Visibility {
    pub fn stopped(&mut self, session: u64, now: Instant) {
        self.pending = Some((session, now + GRACE));
    }

    pub fn transition(&mut self, intent: Intent, apply: impl FnOnce(bool) -> Result<(), String>) -> Result<(), String> {
        let mut next = *self;
        let show = match intent {
            Intent::Start => {
                next.pending = None;
                true
            }
            Intent::Manual(show) => {
                let show = show.unwrap_or(!self.visible);
                next.pending = None;
                if self.preview { next.restore = show; }
                show
            }
            Intent::Preview(on, running) => {
                if self.preview == on { return Ok(()); }
                next.preview = on;
                if on {
                    next.restore = self.visible && self.pending.is_none();
                    true
                } else if running {
                    self.visible
                } else {
                    next.pending = None;
                    self.restore
                }
            }
            Intent::Expire(id, now) => {
                if !self.pending.is_some_and(|(owner, due)| owner == id && now >= due) { return Ok(()); }
                next.pending = None;
                self.preview && self.visible
            }
        };
        if show != self.visible { apply(show)?; }
        next.visible = show;
        *self = next;
        Ok(())
    }
}

#[test]
fn grace_and_manual_intent_are_generation_scoped() {
    let now = Instant::now();
    let mut v = Visibility::default();
    let ok = |_| Ok(());
    for ms in [1499, 1500, 1501] {
        v.transition(Intent::Start, ok).unwrap();
        v.stopped(1, now);
        v.transition(Intent::Expire(1, now + Duration::from_millis(ms)), ok).unwrap();
        assert_eq!(v.visible, ms < 1500);
    }
    v.transition(Intent::Start, ok).unwrap();
    v.stopped(1, now);
    v.transition(Intent::Manual(Some(true)), ok).unwrap();
    v.transition(Intent::Expire(1, now + GRACE), ok).unwrap();
    assert!(v.visible);
    v.stopped(2, now);
    v.transition(Intent::Expire(1, now + GRACE), ok).unwrap();
    assert!(v.visible);
    v.transition(Intent::Preview(true, false), ok).unwrap();
    v.transition(Intent::Expire(2, now + GRACE), ok).unwrap();
    assert!(v.visible);
    v.transition(Intent::Preview(false, false), ok).unwrap();
    assert!(!v.visible);
    assert!(v.transition(Intent::Start, |_| Err("OS failure".into())).is_err());
    assert!(!v.visible);
}
