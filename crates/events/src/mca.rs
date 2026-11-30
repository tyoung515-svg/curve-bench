//! Machine-check (MCA) status decoding for the `MCi_STATUS` value WHEA carries for a Ryzen core.
//! Bank names come from an earlier PowerShell decoder (`whea-decode.ps1`); the status bit layout is the
//! architectural one (the same bits Intel and AMD both document).

/// Bank names used on Zen 4/5 cores (from whea-decode.ps1). Unknown banks have no name.
pub fn bank_name(bank: u32) -> Option<&'static str> {
    Some(match bank {
        0 => "LS (load/store)",
        1 => "IF (instr fetch)",
        2 => "L2",
        3 => "DE (decode)",
        5 => "EX (execute)",
        6 => "FP",
        7..=10 => "L3",
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McaStatus(pub u64);

impl McaStatus {
    fn bit(&self, n: u32) -> bool {
        self.0 >> n & 1 == 1
    }
    pub fn valid(&self) -> bool {
        self.bit(63)
    }
    pub fn overflow(&self) -> bool {
        self.bit(62)
    }
    /// UC: the error was NOT corrected by hardware.
    pub fn uncorrected(&self) -> bool {
        self.bit(61)
    }
    pub fn enabled(&self) -> bool {
        self.bit(60)
    }
    pub fn misc_valid(&self) -> bool {
        self.bit(59)
    }
    pub fn addr_valid(&self) -> bool {
        self.bit(58)
    }
    /// PCC: processor context corrupt.
    pub fn context_corrupt(&self) -> bool {
        self.bit(57)
    }
    pub fn syndrome_valid(&self) -> bool {
        self.bit(53)
    }
    pub fn deferred(&self) -> bool {
        self.bit(44)
    }
    pub fn poison(&self) -> bool {
        self.bit(43)
    }
    /// Architectural MCA error code (low 16 bits).
    pub fn error_code(&self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }
    /// AMD extended error code (bits 21:16).
    pub fn ext_code(&self) -> u8 {
        (self.0 >> 16 & 0x3F) as u8
    }

    /// One-line description: what the code means and which flags are set.
    pub fn describe(&self) -> String {
        let mut s = describe_error_code(self.error_code());
        s.push_str(&format!(
            " (code 0x{:04X}, ext 0x{:02X})",
            self.error_code(),
            self.ext_code()
        ));
        let mut flags = vec![if self.uncorrected() {
            "UC: not corrected"
        } else {
            "UC=0: corrected"
        }];
        if self.overflow() {
            flags.push("OVER");
        }
        if self.context_corrupt() {
            flags.push("PCC");
        }
        if self.addr_valid() {
            flags.push("ADDRV");
        }
        if self.misc_valid() {
            flags.push("MISCV");
        }
        if self.deferred() {
            flags.push("deferred");
        }
        if self.poison() {
            flags.push("poison");
        }
        s.push_str("; ");
        s.push_str(&flags.join(", "));
        s
    }
}

/// Architectural error-code decode for the two forms that matter on a core: cache hierarchy
/// (`0000 0001 RRRR TTLL`) and TLB (`0000 0000 0001 TTLL`). Everything else stays numeric.
pub fn describe_error_code(code: u16) -> String {
    let ll = match code & 3 {
        0 => "L0",
        1 => "L1",
        2 => "L2",
        _ => "generic level",
    };
    let tt = match code >> 2 & 3 {
        0 => "instruction",
        1 => "data",
        2 => "generic",
        _ => "reserved",
    };
    if code >> 8 == 0x01 {
        let rrrr = match code >> 4 & 0xF {
            0 => "generic error",
            1 => "read",
            2 => "write",
            3 => "data read",
            4 => "data write",
            5 => "instruction fetch",
            6 => "prefetch",
            7 => "eviction",
            8 => "snoop",
            _ => "reserved operation",
        };
        return format!("{ll} {tt} cache, {rrrr}");
    }
    if code >> 4 == 0x001 {
        return format!("{ll} {tt} TLB error");
    }
    match code {
        0 => "no error".to_string(),
        1 => "unclassified error".to_string(),
        2 => "microcode ROM parity error".to_string(),
        3 => "external error".to_string(),
        4 => "FRC error".to_string(),
        _ => "unclassified error code".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_core1_signature() {
        // the status all ten core-1 WHEA 47 records carry
        let s = McaStatus(0x9C20_4000_000D_0175);
        assert!(s.valid() && s.enabled() && s.misc_valid() && s.addr_valid());
        assert!(!s.uncorrected() && !s.overflow() && !s.context_corrupt());
        assert_eq!(s.error_code(), 0x0175);
        assert_eq!(s.ext_code(), 0x0D);
        assert_eq!(describe_error_code(0x0175), "L1 data cache, eviction");
        assert!(s.describe().contains("UC=0: corrected"));
    }

    #[test]
    fn uncorrected_bit() {
        assert!(McaStatus(0xBC20_4000_0000_0175).uncorrected());
    }

    #[test]
    fn other_codes() {
        assert_eq!(describe_error_code(0x0185), "L1 data cache, snoop");
        assert_eq!(describe_error_code(0x0015), "L1 data TLB error");
        assert_eq!(describe_error_code(0), "no error");
        assert_eq!(bank_name(0), Some("LS (load/store)"));
        assert_eq!(bank_name(4), None);
        assert_eq!(bank_name(9), Some("L3"));
    }
}
