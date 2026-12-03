//! OS-neutral DDR5 SPD5118 hub knowledge shared by the Linux (spd5118 hwmon) and Windows (PawnIO SmbusPIIX4) backends:
//! hub address -> slot name, the SMBus read allowlist and the temperature decoder (JEDEC JESD300-5 / Linux
//! `drivers/hwmon/spd5118.c`).
//!
//! STRICTLY READ-ONLY. An SMBus write to an SPD hub can corrupt the DIMM's SPD and stop the PC booting, so nothing here
//! can express one: the allowlist only passes SMBus *read* byte/word transfers to a few fixed management registers
//! (MR, command < 0x80, which never needs the hub's page register: that would be a write). Register 0x00-0x7F are the
//! hub's management registers whatever page the EEPROM window is on.

/// DDR5 SPD hub I2C address -> AM5 slot name. 0x50..0x53 are the four slots in board order (A1, A2, B1, B2).
pub fn dimm_slot_for_addr(addr: u16) -> Option<&'static str> {
    match addr {
        0x50 => Some("A1"),
        0x51 => Some("A2"),
        0x52 => Some("B1"),
        0x53 => Some("B2"),
        _ => None,
    }
}

/// SMBus transfer protocol numbers the PIIX4 module uses (Linux `I2C_SMBUS_*`).
pub const PROTO_BYTE_DATA: u64 = 2;
pub const PROTO_WORD_DATA: u64 = 3;
/// Direction flag in the module's request: 1 = read. 0 (write) is never sent.
pub const SMBUS_READ: u64 = 1;

/// MR0:MR1, the device type word. A DDR5 SPD hub reads 0x51 then 0x18; as a little-endian word that is 0x1851.
pub const MR_TYPE: u8 = 0x00;
pub const SPD5118_TYPE_WORD: u16 = 0x1851;
/// MR5, device capability: bit 1 = temperature sensor supported.
pub const MR_CAPABILITY: u8 = 0x05;
/// MR49:MR50, the temperature (low byte first).
pub const MR_TEMP: u8 = 0x31;

/// Highest hub address benchd will address; the whole window is 0x50..=0x57 (eight slots).
pub const HUB_ADDR_FIRST: u16 = 0x50;
pub const HUB_ADDR_LAST: u16 = 0x57;

/// The only (register, protocol) pairs benchd will read from a hub.
pub const READ_ALLOWLIST: [(u8, u64); 3] = [(MR_TYPE, PROTO_WORD_DATA), (MR_CAPABILITY, PROTO_BYTE_DATA), (MR_TEMP, PROTO_WORD_DATA)];

/// Whether a request may reach the driver: a READ of an allowlisted management register of a hub address.
pub fn smbus_xfer_allowed(addr: u16, read_write: u64, command: u8, protocol: u64) -> bool {
    read_write == SMBUS_READ && (HUB_ADDR_FIRST..=HUB_ADDR_LAST).contains(&addr) && READ_ALLOWLIST.contains(&(command, protocol))
}

/// Does the MR0:MR1 word identify a DDR5 SPD hub?
pub fn is_spd5118(type_word: u16) -> bool {
    type_word == SPD5118_TYPE_WORD
}

/// MR5 bit 1: the hub has a temperature sensor.
pub fn has_temp_sensor(capability: u8) -> bool {
    capability & 0x02 != 0
}

/// MR49:MR50 as a little-endian word -> degrees C. Bits [12:2] are an 11-bit two's complement count of 0.25 C (bits 15:13
/// are reserved/zero); `None` outside a plausible DIMM range so a garbage read never becomes a sensor value.
pub fn temp_from_word(word: u16) -> Option<f64> {
    let raw = ((word >> 2) & 0x7FF) as i32;
    let signed = if raw & 0x400 != 0 { raw - 0x800 } else { raw };
    let c = signed as f64 * 0.25;
    (-40.0..=125.0).contains(&c).then_some(c)
}

/// What a backend's SMBus read returns: `Err` = refused / bus or mutex unavailable (try again later); `Ok(Err)` = the module
/// answered with a failure (typically no device at that address); `Ok(Ok(v))` = the register value.
pub type SmbusRead<'a> = &'a mut dyn FnMut(u16, u8, bool) -> Result<Result<u16, String>, String>;

/// Which of the four mapped slot addresses hold a DDR5 SPD hub with a temperature sensor. `None` if the bus could not be
/// used at all this time (mutex busy ...): the caller should try again later instead of caching "no DIMMs".
pub fn discover_hubs(read: SmbusRead) -> Option<Vec<u16>> {
    let mut found = Vec::new();
    for addr in HUB_ADDR_FIRST..=HUB_ADDR_LAST {
        if dimm_slot_for_addr(addr).is_none() {
            continue;
        }
        match read(addr, MR_TYPE, true) {
            Err(_) => return None,
            Ok(Err(_)) => continue,
            Ok(Ok(w)) if is_spd5118(w) => match read(addr, MR_CAPABILITY, false) {
                Err(_) => return None,
                Ok(Ok(cap)) if has_temp_sensor(cap as u8) => found.push(addr),
                Ok(_) => {}
            },
            Ok(Ok(_)) => {}
        }
    }
    Some(found)
}

/// One temperature per discovered hub as `(slot, C)`; a hub that does not answer, or answers an implausible value, is
/// simply left out (absent = no reading).
pub fn read_temps(hubs: &[u16], read: SmbusRead) -> Vec<(&'static str, f64)> {
    hubs.iter()
        .filter_map(|&a| {
            let slot = dimm_slot_for_addr(a)?;
            let w = read(a, MR_TEMP, true).ok()?.ok()?;
            Some((slot, temp_from_word(w)?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots() {
        assert_eq!(dimm_slot_for_addr(0x50), Some("A1"));
        assert_eq!(dimm_slot_for_addr(0x53), Some("B2"));
        assert_eq!(dimm_slot_for_addr(0x54), None);
    }

    #[test]
    fn temp_decode() {
        // 35.5 C = 142 counts = 0x08E << 2 = 0x238
        assert_eq!(temp_from_word(0x0238), Some(35.5));
        assert_eq!(temp_from_word(0x0000), Some(0.0));
        assert_eq!(temp_from_word(0x0004), Some(0.25));
        // 85 C = 340 counts
        assert_eq!(temp_from_word(340 << 2), Some(85.0));
        // -1 C = -4 counts = 0x7FC in 11 bits
        assert_eq!(temp_from_word(0x7FC << 2), Some(-1.0));
        // reserved bits [15:13] and [1:0] are ignored
        assert_eq!(temp_from_word(0xE000 | 0x0238 | 0x3), Some(35.5));
        // most negative / most positive counts are implausible for a DIMM
        assert_eq!(temp_from_word(0x400 << 2), None);
        assert_eq!(temp_from_word(0x3FF << 2), None);
    }

    #[test]
    fn identify() {
        assert!(is_spd5118(0x1851));
        assert!(!is_spd5118(0x0000));
        assert!(!is_spd5118(0xFFFF));
        assert!(has_temp_sensor(0x02));
        assert!(has_temp_sensor(0xFF));
        assert!(!has_temp_sensor(0x00));
    }

    #[test]
    fn allowlist_is_read_only_and_narrow() {
        for a in HUB_ADDR_FIRST..=HUB_ADDR_LAST {
            assert!(smbus_xfer_allowed(a, SMBUS_READ, MR_TEMP, PROTO_WORD_DATA));
            assert!(smbus_xfer_allowed(a, SMBUS_READ, MR_TYPE, PROTO_WORD_DATA));
            assert!(smbus_xfer_allowed(a, SMBUS_READ, MR_CAPABILITY, PROTO_BYTE_DATA));
        }
        // never a write, whatever the register
        for cmd in 0..=0xFFu16 {
            for proto in 0..=8u64 {
                assert!(!smbus_xfer_allowed(0x50, 0, cmd as u8, proto), "write allowed cmd {cmd:#x} proto {proto}");
                assert!(!smbus_xfer_allowed(0x50, 2, cmd as u8, proto), "bad direction allowed");
            }
        }
        // page select / MR11 legacy mode / EEPROM window / clear registers / wrong width / other devices
        for cmd in [0x0Bu8, 0x13, 0x14, 0x1A, 0x80, 0xFF] {
            assert!(!smbus_xfer_allowed(0x50, SMBUS_READ, cmd, PROTO_BYTE_DATA));
            assert!(!smbus_xfer_allowed(0x50, SMBUS_READ, cmd, PROTO_WORD_DATA));
        }
        assert!(!smbus_xfer_allowed(0x50, SMBUS_READ, MR_TEMP, PROTO_BYTE_DATA));
        assert!(!smbus_xfer_allowed(0x50, SMBUS_READ, MR_TEMP, 5));
        assert!(!smbus_xfer_allowed(0x4F, SMBUS_READ, MR_TEMP, PROTO_WORD_DATA));
        assert!(!smbus_xfer_allowed(0x58, SMBUS_READ, MR_TEMP, PROTO_WORD_DATA));
        assert!(!smbus_xfer_allowed(0x37, SMBUS_READ, MR_TEMP, PROTO_WORD_DATA));
    }

    #[test]
    fn discovery_and_readings() {
        // hubs at 0x51 and 0x53 (a 2-DIMM board in A2/B2); 0x50/0x52 NAK
        let mut calls = Vec::new();
        let mut bus = |a: u16, c: u8, w: bool| -> Result<Result<u16, String>, String> {
            calls.push((a, c, w));
            Ok(match (a, c) {
                (0x51 | 0x53, MR_TYPE) => Ok(0x1851),
                (0x51 | 0x53, MR_CAPABILITY) => Ok(0x0A),
                (0x51, MR_TEMP) => Ok(0x0238),
                (0x53, MR_TEMP) => Ok(0x0240),
                _ => Err("NO_SUCH_DEVICE".to_string()),
            })
        };
        let hubs = discover_hubs(&mut bus).unwrap();
        assert_eq!(hubs, vec![0x51, 0x53]);
        assert_eq!(read_temps(&hubs, &mut bus), vec![("A2", 35.5), ("B2", 36.0)]);
        assert!(calls.iter().all(|&(a, c, w)| smbus_xfer_allowed(a, SMBUS_READ, c, if w { PROTO_WORD_DATA } else { PROTO_BYTE_DATA })));
    }

    #[test]
    fn busy_bus_is_not_cached_as_no_dimms() {
        let mut busy = |_: u16, _: u8, _: bool| -> Result<Result<u16, String>, String> { Err("global mutex busy".into()) };
        assert_eq!(discover_hubs(&mut busy), None);
        // a non-SPD5118 device (e.g. DDR4 SPD) and a hub without a sensor are not DIMM temps
        let mut other = |_: u16, c: u8, _: bool| -> Result<Result<u16, String>, String> { Ok(Ok(if c == MR_TYPE { 0x0A51 } else { 0 })) };
        assert_eq!(discover_hubs(&mut other), Some(vec![]));
        let mut nosensor = |_: u16, c: u8, _: bool| -> Result<Result<u16, String>, String> { Ok(Ok(if c == MR_TYPE { 0x1851 } else { 0 })) };
        assert_eq!(discover_hubs(&mut nosensor), Some(vec![]));
        // implausible temperature -> no reading
        assert!(read_temps(&[0x50], &mut |_, _, _| Ok(Ok(0x0000_u16 | (0x400 << 2)))).is_empty());
    }
}
