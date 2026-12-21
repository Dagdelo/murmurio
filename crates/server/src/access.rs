use crate::random_id;
use anyhow::{Result, ensure};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};
use tokio::sync::watch;

struct Login {
    expires: Instant,
    revoked: watch::Sender<bool>,
}

#[derive(Default)]
pub struct Access {
    pub unlocked: bool,
    code: Option<(String, Instant)>,
    issued: VecDeque<Instant>,
    guesses: VecDeque<Instant>,
    sessions: HashMap<String, Login>,
}

fn allowed(history: &mut VecDeque<Instant>) -> bool {
    while history
        .front()
        .is_some_and(|at| at.elapsed() >= Duration::from_secs(60))
    {
        history.pop_front();
    }
    if history.len() >= 5 {
        return false;
    }
    history.push_back(Instant::now());
    true
}

impl Access {
    pub fn issue(&mut self) -> Result<String> {
        ensure!(
            self.unlocked && allowed(&mut self.issued),
            "pairing unavailable"
        );
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
        let code = format!("{:010}", u64::from_le_bytes(bytes) % 10_000_000_000);
        self.code = Some((code.clone(), Instant::now() + Duration::from_secs(60)));
        Ok(code)
    }

    pub fn exchange(&mut self, code: &str) -> Result<String> {
        ensure!(self.unlocked && allowed(&mut self.guesses), "access denied");
        let valid = self.code.as_ref().is_some_and(|(expected, until)| {
            *until > Instant::now() && code.len() == 10 && expected == code
        });
        ensure!(valid, "access denied");
        if self.sessions.len() >= 8 {
            let inactive = self
                .sessions
                .iter()
                .filter(|(_, s)| s.revoked.receiver_count() == 0)
                .min_by_key(|(_, s)| s.expires)
                .map(|(token, _)| token.clone());
            let Some(token) = inactive else {
                anyhow::bail!("login limit reached")
            };
            self.logout(&token);
        }
        self.code = None;
        let token = format!("{}{}", random_id()?, random_id()?);
        self.sessions.insert(
            token.clone(),
            Login {
                expires: Instant::now() + Duration::from_secs(12 * 3600),
                revoked: watch::channel(false).0,
            },
        );
        Ok(token)
    }

    pub fn valid(&self, token: &str) -> bool {
        self.unlocked
            && self
                .sessions
                .get(token)
                .is_some_and(|s| s.expires > Instant::now())
    }

    pub fn subscribe(&self, token: &str) -> Option<watch::Receiver<bool>> {
        self.sessions
            .get(token)
            .filter(|s| s.revoked.receiver_count() < 2)
            .map(|s| s.revoked.subscribe())
    }

    pub fn transfer(&self, token: &str) -> Option<watch::Receiver<bool>> {
        self.sessions.get(token).map(|s| s.revoked.subscribe())
    }

    pub fn logout(&mut self, token: &str) {
        if let Some(s) = self.sessions.remove(token) {
            s.revoked.send_replace(true);
        }
    }

    pub fn revoke(&mut self) {
        self.unlocked = false;
        self.code = None;
        for (_, s) in self.sessions.drain() {
            s.revoked.send_replace(true);
        }
    }

    pub fn expired(&self) -> Vec<String> {
        self.sessions
            .iter()
            .filter(|(_, s)| s.expires <= Instant::now())
            .map(|(k, _)| k.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codes_and_all_browser_streams_end_at_lock() {
        let mut auth = Access::default();
        assert!(auth.issue().is_err());
        auth.unlocked = true;
        let code = auth.issue().unwrap();
        assert_eq!(code.len(), 10);
        let login = auth.exchange(&code).unwrap();
        assert!(auth.exchange(&code).is_err());
        let receiver = auth.subscribe(&login).unwrap();
        let pending = auth.issue().unwrap();
        auth.revoke();
        assert!(*receiver.borrow());
        auth.unlocked = true;
        assert!(auth.exchange(&pending).is_err());
        assert!(!auth.valid(&login));
    }

    #[test]
    fn a_closed_tab_cannot_permanently_block_login() {
        let mut auth = Access {
            unlocked: true,
            ..Access::default()
        };
        let mut first = None;
        for _ in 0..9 {
            auth.issued.clear();
            auth.guesses.clear();
            let code = auth.issue().unwrap();
            let token = auth.exchange(&code).unwrap();
            first.get_or_insert_with(|| auth.subscribe(&token).unwrap());
            assert!(auth.valid(&token));
        }
        assert_eq!(auth.sessions.len(), 8);
        assert!(!*first.unwrap().borrow());
    }
}
