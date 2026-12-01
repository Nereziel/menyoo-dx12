//! Build-specific wallet helpers for offline Story Mode.
//! Research reference: https://github.com/KillianG/gta6-mod-sdk/blob/main/src/game/wallet.cpp
//! (MIT). Only call from the simulation thread. A different PE or code signature
//! disables this backend. The Rust implementation does not catch engine SEH faults.
use crate::trainer::{known_waypoint_build, safe_read};

pub const CASH_CURRENCY_HASH: u32 = 0x96F2_DE61;
pub const MONEY_ITEM_HASH: u32 = 0x7C40_7083;
pub const MAX_BALANCE: i64 = 2_000_000_000;
const CASH: u64 = 0x00B7_C9E0;
const STASH: u64 = 0x00B7_C990;
const BANK: u64 = 0x00B7_C910;
const TOTAL: u64 = 0x00B7_CA30;
const HUD: u64 = 0x00B7_CA60;
const READY: u64 = 0x0012_9270;
const DEF: u64 = 0x0333_8D40;
const EACH: u64 = 0x02EB_7360;
const LOOKUP: u64 = 0x02EB_6CA0;
const COPY: u64 = 0x008D_04C0;
const DROP: u64 = 0x0000_4380;

const BALANCE_SIGNATURES: &[(u64, [u8; 12])] = &[
    (CASH, [0x48,0x83,0xEC,0x28,0x48,0x8B,0x05,0x4D,0xA4,0xFD,0x09,0x48]),
    (STASH,[0x48,0x83,0xEC,0x28,0x48,0x8B,0x05,0x9D,0xA4,0xFD,0x09,0x48]),
    (BANK, [0x48,0x83,0xEC,0x28,0x48,0x8B,0x05,0x1D,0xA5,0xFD,0x09,0x48]),
    (TOTAL,[0x48,0x83,0xEC,0x28,0x48,0x8B,0x05,0xFD,0xA3,0xFD,0x09,0x48]),
];
const SCAN_SIGNATURES: &[(u64, [u8; 12])] = &[
    (READY,[0x48,0x89,0xD0,0x48,0x85,0xD2,0x74,0x0A,0x89,0xCA,0x48,0x89]),
    (DEF,[0x56,0x48,0x8B,0x05,0x58,0xE8,0x87,0x07,0x48,0x85,0xC0,0x74]),
    (EACH,[0x41,0x56,0x56,0x57,0x53,0x48,0x81,0xEC,0xF8,0x00,0x00,0x00]),
    (LOOKUP,[0x56,0x57,0x66,0x85,0xD2,0x74,0x6D,0x0F,0xB7,0xD2,0xC1,0xE2]),
    (COPY,[0x48,0x85,0xC9,0x74,0x08,0xC5,0xF8,0x10,0x02,0xC5,0xF8,0x11]),
    (DROP,[0xC3,0xCC,0xCC,0xCC,0xCC,0xCC,0xCC,0xCC,0xCC,0xCC,0xCC,0xCC]),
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
        let other = self.total.checked_sub(self.cash)?.checked_sub(self.stash)?;
        (other >= self.bank).then_some(other)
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

pub fn post_hud(base: u64, balances: Balances) -> bool {
    const SIG: [u8; 12] = [0x48,0x83,0xEC,0x48,0x48,0x8D,0x44,0x24,0x40,0x4C,0x8D,0x5C];
    if balances.other_accounts().is_none() || !matches(base, &[(HUD, SIG)]) { return false; }
    let post: extern "system" fn(i64, i64, i64, i64) =
        unsafe { std::mem::transmute((base + HUD) as usize) };
    post(balances.total, balances.cash, balances.stash, balances.bank);
    true
}

type Lookup = extern "system" fn(u64, u16, u32, u32) -> u64;
struct Scan {
    lookup: Lookup,
    items: [u64; 8],
    used: usize,
    invalid: bool,
}
#[repr(C, align(16))]
struct Callback {
    data: [usize; 10],
    invoke: usize,
    copy: usize,
    destroy: usize,
}

extern "system" fn collect(payload: usize, element: u64, variant: u32) -> u32 {
    let Some(scan_addr) = safe_read::<usize>(payload) else { return 0; };
    if scan_addr < 0x10000 { return 0; }
    // The title invokes the callback synchronously with our stack-owned Scan payload.
    let scan = unsafe { &mut *(scan_addr as *mut Scan) };
    if element < 0x10000 { scan.invalid = true; return 0; }
    let (Some(list), Some(count)) = (
        safe_read::<u64>((element + 8) as usize),
        safe_read::<u16>((element + 0x10) as usize),
    ) else { scan.invalid = true; return 0; };
    if count == 0 { return 1; }
    if list < 0x10000 || count > 4096 { scan.invalid = true; return 0; }
    let item = (scan.lookup)(list, count, MONEY_ITEM_HASH, variant);
    if item == 0 { return 1; }
    if item < 0x10000 { scan.invalid = true; return 0; }
    if !scan.items[..scan.used].contains(&item) {
        if scan.used >= scan.items.len() { scan.invalid = true; return 0; }
        scan.items[scan.used] = item;
        scan.used += 1;
    }
    1
}

/// None means unsupported build. A supported scan refuses missing or ambiguous items.
pub fn find_cash_item(base: u64, ped: u64) -> Result<Option<u64>, &'static str> {
    if !matches(base, SCAN_SIGNATURES) { return Ok(None); }
    let id = safe_read::<u32>((ped + 0x0C) as usize).ok_or("Player inventory ID unreadable.")?;
    let storage = safe_read::<u64>((ped + 0x10) as usize).filter(|&p| p > 0x10000)
        .ok_or("Player inventory storage unavailable.")?;
    let ready: extern "system" fn(u32, u64) -> u32 = unsafe { std::mem::transmute((base + READY) as usize) };
    if ready(id, storage) == 0 { return Err("Player currency inventory not ready."); }
    let definition: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute((base + DEF) as usize) };
    let currency = definition(CASH_CURRENCY_HASH);
    if currency < 0x10000 { return Err("Cash currency definition unavailable."); }
    let mut scan = Scan {
        lookup: unsafe { std::mem::transmute((base + LOOKUP) as usize) },
        items: [0; 8], used: 0, invalid: false,
    };
    let mut callback = Callback {
        data: [0; 10],
        invoke: collect as *const () as usize,
        copy: (base + COPY) as usize,
        destroy: (base + DROP) as usize,
    };
    callback.data[0] = &mut scan as *mut Scan as usize;
    let each: extern "system" fn(u64, u64, *mut Callback) =
        unsafe { std::mem::transmute((base + EACH) as usize) };
    each(ped, currency, &mut callback);
    if scan.invalid || scan.used != 1 { return Err("Cash inventory item missing or ambiguous."); }
    let item = scan.items[0];
    if item_type(item) != Some(MONEY_ITEM_HASH) { return Err("Cash item type failed validation."); }
    Ok(Some(item))
}

pub fn item_type(item: u64) -> Option<u32> {
    let definition = safe_read::<u64>((item + 0x38) as usize)?;
    if definition < 0x10000 { return None; }
    safe_read::<u32>((definition + 8) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wallet_callback_layout_matches_title() {
        assert_eq!(std::mem::offset_of!(Callback, invoke), 0x50);
        assert_eq!(std::mem::offset_of!(Callback, destroy), 0x60);
        assert_eq!(std::mem::align_of::<Callback>(), 16);
    }
    #[test]
    fn wallet_total_does_not_double_count_bank() {
        assert_eq!(Balances { cash: 100, stash: 200, bank: 50, total: 400 }.other_accounts(), Some(100));
        assert_eq!(Balances { cash: 100, stash: 200, bank: 50, total: 310 }.other_accounts(), None);
    }
}
