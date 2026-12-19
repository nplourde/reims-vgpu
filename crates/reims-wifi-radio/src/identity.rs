//! Two bounded hardware identities. A replacement removes the old context before
//! adding the new one (the radio has a two-station limit). Failure restores the
//! old context; a failed rollback is fatal, so traffic never resumes half-restored.
use anyhow::{Result, bail};

pub trait Backend {
    fn add(&mut self, slot: usize, mac: [u8; 6]) -> Result<()>;
    fn remove(&mut self, slot: usize) -> Result<()>;
}

#[derive(Default)]
pub struct Identities {
    pub macs: [Option<[u8; 6]>; 2],
}

impl Identities {
    /// Ok(false) means setup failed, but rollback restored the previous state.
    pub fn replace(
        &mut self,
        backend: &mut impl Backend,
        slot: usize,
        mac: Option<[u8; 6]>,
        host: Option<[u8; 6]>,
    ) -> Result<bool> {
        if slot >= 2
            || mac.is_some_and(|m| {
                !crate::wire::valid_mac(&m) || Some(m) == host || Some(m) == self.macs[1 - slot]
            })
        {
            bail!("invalid or conflicting identity");
        }
        let old = self.macs[slot];
        if old == mac {
            return Ok(true);
        }
        if old.is_some() {
            backend.remove(slot)?;
        }
        if let Some(new) = mac
            && let Err(e) = backend.add(slot, new)
        {
            // add must clean up even a partially-created context.
            if let Some(old) = old {
                backend.add(slot, old)?;
            }
            eprintln!("identity setup refused: {e:#}");
            return Ok(false);
        }
        self.macs[slot] = mac;
        Ok(true)
    }

    pub fn clear(&mut self, backend: &mut impl Backend) -> Result<()> {
        for slot in (0..2).rev() {
            if self.macs[slot].is_some() {
                backend.remove(slot)?;
                self.macs[slot] = None;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Mock {
        live: [Option<[u8; 6]>; 2],
        fail: Option<[u8; 6]>,
        fail_all: bool,
    }
    impl Backend for Mock {
        fn add(&mut self, s: usize, m: [u8; 6]) -> Result<()> {
            if self.fail_all || self.fail == Some(m) {
                bail!("injected");
            }
            self.live[s] = Some(m);
            Ok(())
        }
        fn remove(&mut self, s: usize) -> Result<()> {
            self.live[s] = None;
            Ok(())
        }
    }
    #[test]
    fn rotate_disable_rollback_and_station_independence() {
        let a = [2, 1, 2, 3, 4, 5];
        let b = [2, 1, 2, 3, 4, 6];
        let c = [2, 1, 2, 3, 4, 7];
        let mut ids = Identities::default();
        let mut hw = Mock::default();
        assert!(ids.replace(&mut hw, 0, Some(a), None).unwrap());
        assert!(ids.replace(&mut hw, 1, Some(b), None).unwrap());
        assert!(ids.replace(&mut hw, 1, Some(b), None).unwrap());
        hw.fail = Some(c);
        assert!(!ids.replace(&mut hw, 1, Some(c), None).unwrap());
        assert_eq!(hw.live, [Some(a), Some(b)]);
        assert_eq!(ids.macs, hw.live);
        assert!(ids.replace(&mut hw, 1, Some(a), None).is_err());
        hw.fail = None;
        assert!(ids.replace(&mut hw, 1, Some(c), None).unwrap());
        assert!(ids.replace(&mut hw, 1, None, None).unwrap());
        assert_eq!(hw.live, [Some(a), None]);
        ids.clear(&mut hw).unwrap();
        assert_eq!(hw.live, [None, None]);
    }

    #[test]
    fn failed_rollback_is_fatal_not_a_successful_partial_identity() {
        let a = [2, 1, 2, 3, 4, 5];
        let b = [2, 1, 2, 3, 4, 6];
        let mut ids = Identities::default();
        let mut hw = Mock::default();
        assert!(ids.replace(&mut hw, 1, Some(a), None).unwrap());
        hw.fail_all = true;
        assert!(ids.replace(&mut hw, 1, Some(b), None).is_err());
        assert_eq!(hw.live, [None, None]);
        assert!(ids.replace(&mut hw, 2, Some(b), None).is_err());
        assert!(ids.replace(&mut hw, 0, Some(b), Some(b)).is_err());
    }
}
