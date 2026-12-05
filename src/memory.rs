//! How tight memory is on this Mac, as macOS itself says: its memory
//! pressure level (`kern.memorystatus_vm_pressure_level`: normal, warning,
//! critical) and the swap in use (`vm.swapusage`). The bug spaces' line
//! (`crate::findings`) waits while it is tight: a new space is a session, a
//! worktree and often a dev server more.
//!
//! The level is the signal that comes back down: macOS adds swap files as it
//! needs them, so the swap's own total is always nearly used, and pages stay
//! in swap long after the pressure is gone.

use std::process::Command;

/// macOS's memory pressure level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    #[default]
    Normal,
    Warning,
    Critical,
}

impl Pressure {
    /// From `kern.memorystatus_vm_pressure_level` (1, 2, 4).
    pub fn of_level(level: u64) -> Pressure {
        match level {
            4.. => Pressure::Critical,
            2 | 3 => Pressure::Warning,
            _ => Pressure::Normal,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Pressure::Normal => "normal",
            Pressure::Warning => "warning",
            Pressure::Critical => "critical",
        }
    }
}

/// What macOS says about memory now.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Memory {
    pub pressure: Pressure,
    /// Swap in use and in all, in MB.
    pub swap_used_mb: f64,
    pub swap_total_mb: f64,
}

impl Memory {
    /// As macOS says now. None: it didn't say (not a Mac, or sysctl failed).
    pub fn now() -> Option<Memory> {
        let out = Command::new("/usr/sbin/sysctl").args(["-n", "kern.memorystatus_vm_pressure_level", "vm.swapusage"]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        parse(&String::from_utf8_lossy(&out.stdout))
    }

    pub fn swap_used_gb(&self) -> f64 {
        self.swap_used_mb / 1024.0
    }

    /// "memory pressure warning, 16.1 GB of swap in use".
    pub fn said(&self) -> String {
        format!("memory pressure {}, {:.1} GB of swap in use", self.pressure.word(), self.swap_used_gb())
    }
}

/// `sysctl -n kern.memorystatus_vm_pressure_level vm.swapusage`'s two lines:
/// "2" and "total = 18432.00M  used = 16482.50M  free = 1949.50M  (encrypted)".
pub fn parse(text: &str) -> Option<Memory> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let level: u64 = lines.next()?.parse().ok()?;
    let words: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
    // "used = 16482.50M": the word, "=", the size with its unit.
    let field = |name: &str| -> f64 {
        words
            .windows(3)
            .find(|w| w[0] == name && w[1] == "=")
            .and_then(|w| {
                let v = w[2];
                let (n, unit) = v.split_at(v.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(v.len()));
                let n: f64 = n.parse().ok()?;
                Some(match unit {
                    "G" => n * 1024.0,
                    "K" => n / 1024.0,
                    _ => n,
                })
            })
            .unwrap_or(0.0)
    };
    Some(Memory { pressure: Pressure::of_level(level), swap_used_mb: field("used"), swap_total_mb: field("total") })
}

/// Waiting for memory (`[findings] memory`): from this level on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Guard {
    #[default]
    Off,
    Warning,
    Critical,
}

impl Guard {
    /// "warning" (and anything unknown: the safe side), "critical", "off".
    pub fn of(word: &str) -> Guard {
        match word.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "none" | "false" => Guard::Off,
            "critical" => Guard::Critical,
            _ => Guard::Warning,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Guard::Off => "off",
            Guard::Warning => "warning",
            Guard::Critical => "critical",
        }
    }

    /// Whether `m` is as tight as this guards against.
    pub fn holds(self, m: &Memory) -> bool {
        match self {
            Guard::Off => false,
            Guard::Warning => m.pressure >= Pressure::Warning,
            Guard::Critical => m.pressure >= Pressure::Critical,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_says_how_tight_memory_is() {
        let m = parse("2\ntotal = 18432.00M  used = 16482.50M  free = 1949.50M  (encrypted)\n").unwrap();
        assert_eq!(m.pressure, Pressure::Warning);
        assert!((m.swap_used_gb() - 16.096).abs() < 0.01 && (m.swap_total_mb - 18432.0).abs() < 0.01, "{m:?}");
        assert_eq!(m.said(), "memory pressure warning, 16.1 GB of swap in use");
        let calm = parse("1\ntotal = 0.00M  used = 0.00M  free = 0.00M  (encrypted)").unwrap();
        assert_eq!((calm.pressure, calm.swap_used_mb), (Pressure::Normal, 0.0));
        assert_eq!(parse("4\ntotal = 2.00G  used = 1.50G  free = 512.00M").unwrap(), Memory { pressure: Pressure::Critical, swap_used_mb: 1536.0, swap_total_mb: 2048.0 });
        assert!(parse("").is_none() && parse("not a level").is_none());
        // Waiting from warning on (the default), from critical on, or never.
        let (warn, crit) = (Memory { pressure: Pressure::Warning, ..calm }, Memory { pressure: Pressure::Critical, ..calm });
        assert!(Guard::of("warning").holds(&warn) && Guard::of("Warning").holds(&crit) && !Guard::of("warning").holds(&calm));
        assert!(!Guard::of("critical").holds(&warn) && Guard::of("critical").holds(&crit));
        assert!(!Guard::of("off").holds(&crit));
        assert_eq!(Guard::of("whatever"), Guard::Warning, "unknown: the safe side");
    }
}
