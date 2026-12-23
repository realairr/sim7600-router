#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    EnableLte,
    DisableLte,
}

const FAILURES: u8 = 3;
const RECOVERIES: u8 = 5;

/// Decides when LTE takes over. Recovery needs more proof than an outage, so a
/// flapping line does not bounce the connection.
#[derive(Debug, Default)]
pub struct Policy {
    failures: u8,
    recoveries: u8,
    active: bool,
}

impl Policy {
    pub fn active(&self) -> bool {
        self.active
    }

    /// Restarts counting from a known state, also after a failed switch.
    pub fn reset(&mut self, active: bool) {
        *self = Self {
            active,
            ..Self::default()
        };
    }

    pub fn observe(&mut self, primary_reachable: bool) -> Action {
        let (counter, other, limit, action) = if primary_reachable {
            (
                &mut self.recoveries,
                &mut self.failures,
                RECOVERIES,
                Action::DisableLte,
            )
        } else {
            (
                &mut self.failures,
                &mut self.recoveries,
                FAILURES,
                Action::EnableLte,
            )
        };
        *other = 0;
        if self.active != primary_reachable {
            return Action::None;
        }
        *counter += 1;
        if *counter < limit {
            return Action::None;
        }
        self.reset(!primary_reachable);
        action
    }
}

#[test]
fn needs_three_failures_in_a_row_then_five_recoveries() {
    let mut policy = Policy::default();
    for ok in [false, true, false, false] {
        assert_eq!(policy.observe(ok), Action::None);
    }
    assert_eq!(policy.observe(false), Action::EnableLte);
    assert!(policy.active());
    for ok in [false, true, true, true, true, false, true, true, true, true] {
        assert_eq!(policy.observe(ok), Action::None);
    }
    assert_eq!(policy.observe(true), Action::DisableLte);
    assert!(!policy.active());
}
