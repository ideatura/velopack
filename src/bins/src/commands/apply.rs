use crate::shared::{self, OperationWait};
use anyhow::{bail, Result};
use std::{ffi::OsString, path::PathBuf};
#[cfg(any(target_os = "windows", test))]
use std::time::Duration;
use velopack::{constants, locator, locator::VelopackLocator};

pub const DEFAULT_UPDATE_HOOK_TIMEOUT_SECS: u64 = 60;
pub const MAX_UPDATE_HOOK_TIMEOUT_SECS: u64 = 5 * 60;
pub const UPDATE_HOOK_TIMEOUT_ENV: &str = "VELOPACK_UPDATE_HOOK_TIMEOUT_SECONDS";
#[cfg(any(target_os = "windows", test))]
const ELEVATED_APPLY_NON_HOOK_BUDGET_SECS: u64 = 10 * 60;

#[cfg(target_os = "linux")]
use super::apply_linux_impl::apply_package_impl;
#[cfg(target_os = "macos")]
use super::apply_osx_impl::apply_package_impl;
#[cfg(target_os = "windows")]
use super::apply_windows_impl::apply_package_impl;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HookRunMode {
    /// Do not run any hooks.
    None,
    /// Run all hooks (pre and post).
    All { timeout_secs: u64 },
    /// Only run post-apply hooks (e.g. --veloapp-updated). Used during legacy migration
    /// where the obsolete hook is irrelevant but the app needs to know it was updated.
    PostOnly { timeout_secs: u64 },
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn elevated_apply_wait_timeout(child_hook_timeout_secs: u64) -> Duration {
    // Preserve the previous ten-minute wait as the budget for extraction and apply work,
    // then account for both hooks because the elevated child always enters apply as All.
    Duration::from_secs(ELEVATED_APPLY_NON_HOOK_BUDGET_SECS.saturating_add(child_hook_timeout_secs.saturating_mul(2)))
}

pub fn apply(
    locator: &VelopackLocator,
    restart: bool,
    wait: OperationWait,
    package: Option<&PathBuf>,
    exe_args: Option<Vec<OsString>>,
    hook_mode: HookRunMode,
) -> Result<VelopackLocator> {
    shared::operation_wait(wait);

    let packages_dir = locator.get_packages_dir();
    let package = package.cloned().or_else(|| locator::find_latest_full_package(&packages_dir).map(|x| x.0));

    match package {
        Some(package) => {
            info!(
                "Getting ready to apply package to {} ver {}: {:?}",
                locator.get_manifest_id(),
                locator.get_manifest_version_full_string(),
                package
            );
            match apply_package_impl(locator, &package, hook_mode) {
                Ok(applied_locator) => {
                    info!(
                        "Package version {} applied successfully.",
                        applied_locator.get_manifest_version_full_string()
                    );
                    // if successful, we want to restart the new version of the app, which could have different metadata
                    if restart {
                        shared::start_package(&applied_locator, exe_args, Some(constants::HOOK_ENV_RESTART))?;
                    }
                    Ok(applied_locator)
                }
                Err(e) => {
                    if restart {
                        shared::start_package(locator, exe_args, Some(constants::HOOK_ENV_RESTART))?;
                    }
                    bail!("Error applying package: {}", e);
                }
            }
        }
        None => {
            if restart {
                shared::start_package(locator, exe_args, Some(constants::HOOK_ENV_RESTART))?;
            }
            bail!("Failed to locate full package to apply. Please provide with the --package {{path}} argument");
        }
    }
}

pub fn configured_update_hook_timeout_secs(cli_value: Option<u64>) -> u64 {
    if let Some(value) = cli_value.filter(|value| is_valid_update_hook_timeout(*value)) {
        return value;
    }

    let env_value = std::env::var(UPDATE_HOOK_TIMEOUT_ENV).ok();
    resolve_update_hook_timeout_secs(None, env_value.as_deref())
}

fn resolve_update_hook_timeout_secs(cli_value: Option<u64>, env_value: Option<&str>) -> u64 {
    if let Some(value) = cli_value.filter(|value| is_valid_update_hook_timeout(*value)) {
        return value;
    }

    if let Some(value) = env_value {
        match value.parse::<u64>() {
            Ok(value) if is_valid_update_hook_timeout(value) => return value,
            _ => warn!(
                "Ignoring invalid {} value {:?}; expected an integer from 1 to {} seconds.",
                UPDATE_HOOK_TIMEOUT_ENV, value, MAX_UPDATE_HOOK_TIMEOUT_SECS
            ),
        }
    }

    DEFAULT_UPDATE_HOOK_TIMEOUT_SECS
}

fn is_valid_update_hook_timeout(value: u64) -> bool {
    (1..=MAX_UPDATE_HOOK_TIMEOUT_SECS).contains(&value)
}

#[cfg(test)]
mod tests {
    use super::{
        elevated_apply_wait_timeout, resolve_update_hook_timeout_secs, DEFAULT_UPDATE_HOOK_TIMEOUT_SECS, MAX_UPDATE_HOOK_TIMEOUT_SECS,
    };
    use std::time::Duration;

    #[test]
    fn elevated_apply_wait_timeout_uses_default_child_hook_budget() {
        let child_hook_timeout_secs = resolve_update_hook_timeout_secs(None, None);

        assert_eq!(child_hook_timeout_secs, DEFAULT_UPDATE_HOOK_TIMEOUT_SECS);
        assert_eq!(elevated_apply_wait_timeout(child_hook_timeout_secs), Duration::from_secs(720));
    }

    #[test]
    fn elevated_apply_wait_timeout_uses_configured_child_hook_budget() {
        let child_hook_timeout_secs = resolve_update_hook_timeout_secs(None, Some("120"));

        assert_eq!(elevated_apply_wait_timeout(child_hook_timeout_secs), Duration::from_secs(840));
        assert_eq!(elevated_apply_wait_timeout(MAX_UPDATE_HOOK_TIMEOUT_SECS), Duration::from_secs(1200));
    }

    #[test]
    fn update_hook_timeout_defaults_to_one_minute() {
        assert_eq!(resolve_update_hook_timeout_secs(None, None), DEFAULT_UPDATE_HOOK_TIMEOUT_SECS);
        assert_eq!(DEFAULT_UPDATE_HOOK_TIMEOUT_SECS, 60);
    }

    #[test]
    fn update_hook_timeout_accepts_environment_override() {
        assert_eq!(resolve_update_hook_timeout_secs(None, Some("120")), 120);
    }

    #[test]
    fn update_hook_timeout_cli_override_takes_precedence() {
        assert_eq!(resolve_update_hook_timeout_secs(Some(90), Some("120")), 90);
    }

    #[test]
    fn update_hook_timeout_rejects_zero_and_invalid_environment_values() {
        assert_eq!(resolve_update_hook_timeout_secs(None, Some("0")), DEFAULT_UPDATE_HOOK_TIMEOUT_SECS);
        assert_eq!(resolve_update_hook_timeout_secs(None, Some("301")), DEFAULT_UPDATE_HOOK_TIMEOUT_SECS);
        assert_eq!(resolve_update_hook_timeout_secs(None, Some("not-a-number")), DEFAULT_UPDATE_HOOK_TIMEOUT_SECS);
    }
}
