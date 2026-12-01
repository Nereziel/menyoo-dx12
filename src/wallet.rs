//! Read-only build-specific wallet balance helpers for offline Story Mode.
//! Cash writes are exclusively handled by the game-owned reward dispatcher.
//! Research reference: https://github.com/KillianG/gta6-mod-sdk/blob/main/src/game/wallet.cpp
//! (MIT). Only call from the simulation thread. A different PE or code signature
//! disables this backend. The Rust implementation does not catch engine SEH faults.
use crate::trainer::{known_waypoint_build, safe_read};

const CASH: u64 = 0x00B7_C9E0;
const STASH: u64 = 0x00B7_C990;
const BANK: u64 = 0x00B7_C910;
const TOTAL: u64 = 0x00B7_CA30;
const BALANCE_SIGNATURES: &[(u64, [u8; 12])] = &[
    (CASH, [0x48,0x83,0xEC,0x28,0x48,0x8B,0x05,0x4D,0xA4,0xFD,0x09,0x48]),
    (STASH,[0x48,0x83,0xEC,0x28,0x48,0x8B,0x05,0x9D,0xA4,0xFD,0x09,0x48]),
    (BANK, [0x48,0x83,0xEC,0x28,0x48,0x8B,0x05,0x1D,0xA5,0xFD,0x09,0x48]),
    (TOTAL,[0x48,0x83,0xEC,0x28,0x48,0x8B,0x05,0xFD,0xA3,0xFD,0x09,0x48]),
];
fn matches(base: u64, signatures: &[(u64, [u8; 12])]) -> bool {
    known_waypoint_build(base) && signatures.iter().all(|&(rva, bytes)| {
        safe_read::<[u8; 12]>((base + rva) as usize) == Some(bytes)
    })
}

#[derive(Clone, Copy, Debug)]
pub struct Balances {
    pub cash: i64,
    pub stash: i64,
    pub bank: i64,
    pub total: i64,
}
impl Balances {
    pub fn other_accounts(self) -> Option<i64> {
        if [self.cash, self.stash, self.bank, self.total].iter().any(|&v| !(0..=1_000_000_000_000).contains(&v)) {
            return None;
        }
        let other = self.total.checked_sub(self.cash)?
            .checked_sub(self.stash)?.checked_sub(self.bank)?;
        (other >= 0).then_some(other)
    }
}

pub fn read_balances(base: u64) -> Option<Balances> {
    if !matches(base, BALANCE_SIGNATURES) { return None; }
    let get = |rva: u64| {
        let fun: extern "system" fn() -> i64 = unsafe { std::mem::transmute((base + rva) as usize) };
        fun()
    };
    let result = Balances { cash: get(CASH), stash: get(STASH), bank: get(BANK), total: get(TOTAL) };
    result.other_accounts()?;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wallet_total_does_not_double_count_bank() {
        assert_eq!(Balances { cash: 100, stash: 200, bank: 50, total: 400 }.other_accounts(), Some(50));
        assert_eq!(Balances { cash: 100, stash: 200, bank: 50, total: 350 }.other_accounts(), Some(0));
        assert_eq!(Balances { cash: 100, stash: 200, bank: 50, total: 310 }.other_accounts(), None);
    }
}
