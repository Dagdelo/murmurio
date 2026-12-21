use serde::{Deserialize, Serialize};
use std::io;

pub const LIMIT: usize = 2 * 1024 * 1024;
pub const TTL: u64 = 3000;
pub const RENEW: u64 = 1000;
pub const BUILD: &str = env!("CARGO_PKG_VERSION");
pub type Nonce = [u8; 16];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Wire {
    Hello {
        version: u32,
        build: String,
        session: u32,
        boot: Nonce,
        rearm: bool,
    },
    Welcome {
        epoch: Nonce,
        limit: usize,
    },
    Beat {
        stamp: u64,
    },
    OwnerState {
        stamp: u64,
        locked: bool,
    },
    Pair(String),
    Open,
    Discover,
    Sources(Vec<u8>),
    Launch {
        generation: u64,
        policy: u64,
        explicit: bool,
        summary: String,
        lock_capture: bool,
    },
    Child {
        generation: u64,
        pid: u32,
        created: u64,
    },
    Lease {
        generation: u64,
        token: Nonce,
        until: u64,
        locked: bool,
        lock_capture: bool,
    },
    Progress {
        token: Nonce,
        until: u64,
    },
    Stop,
    Pause,
    Stopped(u64),
    Reconciled(u64),
    Unconfirmed,
    Control(Vec<u8>),
}

pub fn require(value: bool) -> io::Result<()> {
    if value {
        Ok(())
    } else {
        Err(io::Error::from(io::ErrorKind::PermissionDenied))
    }
}

pub fn frame_len(bytes: &[u8]) -> io::Result<Option<usize>> {
    let Some(header) = bytes.get(..4) else {
        return Ok(None);
    };
    let n = u32::from_le_bytes(header.try_into().unwrap()) as usize;
    require((1..=LIMIT).contains(&n))?;
    Ok((bytes.len() >= n + 4).then_some(n))
}

pub fn check_lease(now: u64, prior: u64, until: u64) -> io::Result<()> {
    require((prior == 0 || now < prior) && prior < until && now < until && until - now <= TTL)
}

#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub enum Latch {
    #[default]
    Unknown,
    Stopped(u64),
    Allowed(u64),
    Active {
        policy: u64,
        boot: Nonce,
    },
}

impl Latch {
    pub fn rearm(&self) -> bool {
        !matches!(self, Self::Allowed(_))
    }

    pub fn begin(
        &self,
        policy: u64,
        explicit: bool,
        reconciled: Option<u64>,
        boot: Nonce,
    ) -> io::Result<Self> {
        require(match self {
            Self::Allowed(old) => policy >= *old,
            Self::Stopped(old) => explicit && reconciled == Some(*old) && policy > *old,
            _ => false,
        })?;
        Ok(Self::Active { policy, boot })
    }

    pub fn after_exit(&self, owner: Nonce) -> Self {
        match *self {
            Self::Active { policy, boot } if boot == owner => Self::Allowed(policy),
            _ => Self::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_confirmed_stop_and_new_policy_rearm() {
        let nonce = [1; 16];
        let active = Latch::Allowed(5).begin(5, false, None, nonce).unwrap();
        assert!(active.rearm());
        assert_eq!(active.after_exit([2; 16]), Latch::Unknown);
        assert_eq!(active.after_exit(nonce), Latch::Allowed(5));
        for marker in [Latch::Unknown, active] {
            assert!(marker.begin(6, true, Some(5), nonce).is_err());
        }
        let stopped = Latch::Stopped(5);
        for (v, explicit, ack) in [
            (5, true, Some(5)),
            (6, false, Some(5)),
            (6, true, None),
            (6, true, Some(4)),
        ] {
            assert!(stopped.begin(v, explicit, ack, nonce).is_err());
        }
        assert!(stopped.begin(6, true, Some(5), nonce).is_ok());
        assert!(Latch::Allowed(6).begin(5, false, None, nonce).is_err());
        assert!(serde_json::from_slice::<Latch>(b"{").is_err());
    }

    #[test]
    fn delayed_or_replayed_lease_never_revives_a_run() {
        assert!(check_lease(1000, 0, 4000).is_ok());
        assert!(check_lease(2000, 4000, 5000).is_ok());
        for (now, prior, until) in [
            (2000, 4000, 4000),
            (4000, 4000, 5000),
            (4000, 0, 4000),
            (2000, 4000, 5001),
        ] {
            assert!(check_lease(now, prior, until).is_err());
        }
        assert_eq!(RENEW * 3, TTL);
    }

    #[test]
    fn bounded_protocol_copes_with_fragments_and_rejects_unknown_fields() {
        let body = serde_json::to_vec(&Wire::Hello {
            version: 1,
            build: BUILD.to_string(),
            session: 1,
            boot: [0; 16],
            rearm: true,
        })
        .unwrap();
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend(&body);
        for i in 0..frame.len() {
            assert_eq!(frame_len(&frame[..i]).unwrap(), None);
        }
        assert_eq!(frame_len(&frame).unwrap(), Some(body.len()));
        assert!(frame_len(&0u32.to_le_bytes()).is_err());
        assert!(frame_len(&((LIMIT + 1) as u32).to_le_bytes()).is_err());
        assert!(serde_json::from_str::<Wire>(r#"{"Beat":{"stamp":2,"extra":1}}"#).is_err());
    }
}
