//! Startup memory policy: SQL cache and DuckDB engine budgets, with validated
//! environment overrides for the cache.

use rowglide_core::{CacheLimits, EngineLimits};
use std::{env, ffi::OsStr};
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

/// Invalid startup cache override supplied through an environment variable.
///
/// Configuration failures are distinct from query failures; each variant names the
/// variable so startup can report exactly which override must be corrected.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ConfigError {
    /// The value is not valid UTF-8, not a plain positive integer, or overflows bytes.
    #[error("{name} must be a positive integer within the supported byte range")]
    InvalidSize {
        /// Environment variable whose value was rejected.
        name: &'static str,
    },
    /// The byte count is valid but cannot be represented by this platform's `usize`.
    #[error("{name} exceeds this platform's address range")]
    AddressRange {
        /// Environment variable whose value was rejected.
        name: &'static str,
    },
}

/// Budgets derived from system RAM and environment overrides before the GUI opens.
pub(crate) struct Limits {
    /// Shared SQL result-cache budgets, including explicit overrides.
    pub(crate) cache: CacheLimits,
    /// DuckDB engine budgets; not configurable through the environment.
    pub(crate) engine: EngineLimits,
}

/// Detect total RAM once, derive the engine budget and apply explicit cache overrides.
/// Detection failure uses each budget's fallback (512 MiB result cache, 2 GiB engine);
/// malformed overrides fail startup with a named error. Only RAM is refreshed,
/// avoiding an unnecessary system-wide process scan.
pub(crate) fn limits() -> Result<Limits, ConfigError> {
    let total = match System::new_with_specifics(
        RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()),
    ) {
        Ok(system) => Some(system.total_memory()),
        Err(error) => {
            eprintln!("Cannot detect system RAM; using fallback memory budgets: {error}");
            None
        }
    };
    Ok(Limits {
        cache: configured_limits(
            total,
            env::var_os("ROWGLIDE_MEMORY_LIMIT_MIB").as_deref(),
            env::var_os("ROWGLIDE_DISK_LIMIT_GIB").as_deref(),
        )?,
        engine: EngineLimits::for_total_memory(total),
    })
}

/// Combine automatic defaults with positive integer overrides, checking byte-size overflow.
/// Explicit memory overrides may exceed the automatic cap; they remain cache budgets, not RSS caps.
fn configured_limits(
    total: Option<u64>,
    memory: Option<&OsStr>,
    disk: Option<&OsStr>,
) -> Result<CacheLimits, ConfigError> {
    let mut limits = CacheLimits::for_total_memory(total);
    if let Some(bytes) = parse_bytes("ROWGLIDE_MEMORY_LIMIT_MIB", memory, 1 << 20)? {
        limits.memory_bytes = usize::try_from(bytes).map_err(|_| ConfigError::AddressRange {
            name: "ROWGLIDE_MEMORY_LIMIT_MIB",
        })?;
    }
    if let Some(bytes) = parse_bytes("ROWGLIDE_DISK_LIMIT_GIB", disk, 1 << 30)? {
        limits.disk_bytes = bytes;
    }
    Ok(limits)
}

/// Parse an optional positive integer in fixed binary units without silently using defaults.
/// Invalid encoding, non-integer text, zero and multiplication overflow are explicit errors.
fn parse_bytes(
    name: &'static str,
    value: Option<&OsStr>,
    unit: u64,
) -> Result<Option<u64>, ConfigError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let bytes = value
        .to_str()
        .and_then(|value| {
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            value
                .parse::<u64>()
                .ok()?
                .checked_mul(unit)
                .filter(|bytes| *bytes > 0)
        })
        .ok_or(ConfigError::InvalidSize { name })?;
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Automatic policy scales with RAM while explicit overrides replace only their own field.
    #[test]
    fn automatic_and_explicit_limits() -> Result<(), ConfigError> {
        let automatic = configured_limits(Some(64 << 30), None, None)?;
        assert_eq!(automatic.memory_bytes as u64, 4 << 30);
        assert_eq!(automatic.disk_bytes, 32 << 30);
        let fallback = configured_limits(None, None, None)?;
        assert_eq!(fallback.memory_bytes, 512 << 20);
        let explicit = configured_limits(
            Some(8 << 30),
            Some(OsStr::new("8192")),
            Some(OsStr::new("64")),
        )?;
        assert_eq!(explicit.memory_bytes as u64, 8 << 30);
        assert_eq!(explicit.disk_bytes, 64 << 30);
        let disk_only = configured_limits(Some(8 << 30), None, Some(OsStr::new("8")))?;
        assert_eq!(disk_only.memory_bytes, 2 << 30);
        assert_eq!(disk_only.disk_bytes, 8 << 30);
        Ok(())
    }

    /// Malformed and overflowing settings fail by name rather than silently lowering budgets.
    #[test]
    fn invalid_overrides_fail_explicitly() {
        for value in [
            "",
            "0",
            "-1",
            "+1",
            "1.5",
            " 4",
            "4GiB",
            "18446744073709551615",
            "18446744073709551616",
        ] {
            let value = Some(OsStr::new(value));
            assert!(
                configured_limits(None, value, None)
                    .is_err_and(|error| error.to_string().contains("ROWGLIDE_MEMORY_LIMIT_MIB"))
            );
            assert!(
                configured_limits(None, None, value)
                    .is_err_and(|error| error.to_string().contains("ROWGLIDE_DISK_LIMIT_GIB"))
            );
        }
    }
}
