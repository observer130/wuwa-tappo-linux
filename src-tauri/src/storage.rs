use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

pub const MAX_SAFE_COUNT: u64 = 9_007_199_254_740_991;
static WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CumulativeClickCount {
    pub count: u64,
    pub cuid: String,
    pub environment: String,
}

#[derive(Default, Serialize, Deserialize)]
struct EnvironmentCounters {
    key_press: u64,
    active_cuid: Option<String>,
    cumulative: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize)]
struct CounterData {
    version: u32,
    environments: BTreeMap<String, EnvironmentCounters>,
    /// Cumulative totals captured right before a local reset, so a later login
    /// can restore the gross click count the user already accumulated. Keyed
    /// by environment and then by account cuid.
    #[serde(default)]
    reset_archive: BTreeMap<String, BTreeMap<String, u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_reset: Option<String>,
}

impl Default for CounterData {
    fn default() -> Self {
        Self {
            version: 1,
            environments: BTreeMap::new(),
            reset_archive: BTreeMap::new(),
            pending_reset: None,
        }
    }
}

pub struct CounterStore {
    path: PathBuf,
    transaction: Mutex<()>,
    /// Test-only failure injection so a failed persist can be exercised even
    /// when the tests run as root, where a read-only directory would not fail.
    #[cfg(test)]
    fail_next_persist: std::sync::atomic::AtomicBool,
}

impl CounterStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            transaction: Mutex::new(()),
            #[cfg(test)]
            fail_next_persist: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn load_key_press(&self, environment: &str) -> Result<u64, String> {
        validate_environment(environment)?;
        let _transaction = self
            .transaction
            .lock()
            .map_err(|_| "counter_store_lock_poisoned")?;
        Ok(self
            .read()?
            .environments
            .get(environment)
            .map_or(0, |entry| entry.key_press))
    }

    pub fn save_key_press(&self, environment: &str, count: u64) -> Result<(), String> {
        validate_environment(environment)?;
        validate_count(count)?;
        let _transaction = self
            .transaction
            .lock()
            .map_err(|_| "counter_store_lock_poisoned")?;
        let mut data = self.read()?;
        reject_pending_save(&data, environment)?;
        data.environments
            .entry(environment.to_owned())
            .or_default()
            .key_press = count;
        self.write(&data)
    }

    pub fn load_cumulative(&self, environment: &str) -> Result<CumulativeClickCount, String> {
        validate_environment(environment)?;
        let _transaction = self
            .transaction
            .lock()
            .map_err(|_| "counter_store_lock_poisoned")?;
        let data = self.read()?;
        let entry = data.environments.get(environment);
        let cuid = entry
            .and_then(|entry| entry.active_cuid.as_deref())
            .unwrap_or("");
        let count = entry
            .and_then(|entry| entry.cumulative.get(cuid))
            .copied()
            .unwrap_or(0);
        Ok(CumulativeClickCount {
            count,
            cuid: cuid.to_owned(),
            environment: environment.to_owned(),
        })
    }

    pub fn save_cumulative(&self, environment: &str, cuid: &str, count: u64) -> Result<(), String> {
        validate_environment(environment)?;
        validate_count(count)?;
        if cuid.trim().is_empty() {
            return Err("counter_account_required".into());
        }
        let _transaction = self
            .transaction
            .lock()
            .map_err(|_| "counter_store_lock_poisoned")?;
        let mut data = self.read()?;
        reject_pending_save(&data, environment)?;
        let entry = data.environments.entry(environment.to_owned()).or_default();
        entry.cumulative.insert(cuid.to_owned(), count);
        entry.active_cuid = Some(cuid.to_owned());
        self.write(&data)
    }

    /// Cumulative total archived for `cuid` right before the local data was
    /// reset, or 0 when the account has never reset on this machine.
    pub fn load_reset_archive(&self, environment: &str, cuid: &str) -> Result<u64, String> {
        validate_environment(environment)?;
        let _transaction = self
            .transaction
            .lock()
            .map_err(|_| "counter_store_lock_poisoned")?;
        Ok(self
            .read()?
            .reset_archive
            .get(environment)
            .and_then(|archive| archive.get(cuid))
            .copied()
            .unwrap_or(0))
    }

    /// Archive the cumulative total before a local reset and clear every
    /// counter of `environment` in one transaction: one lock, one read, one
    /// validation pass and one atomic file replacement. Either the archive is
    /// updated and the environment counters are cleared, or the on-disk store
    /// is left exactly as it was.
    ///
    /// An empty `cuid` (the user is logged out) does not create an archive
    /// entry (there is no account the total can be restored to after the
    /// reset), but the environment counters are still cleared.
    pub fn archive_and_reset(
        &self,
        environment: &str,
        cuid: &str,
        count: u64,
    ) -> Result<(), String> {
        validate_environment(environment)?;
        validate_count(count)?;
        let _transaction = self
            .transaction
            .lock()
            .map_err(|_| "counter_store_lock_poisoned")?;
        let mut data = self.read()?;
        if let Some(pending) = &data.pending_reset {
            return if pending == environment {
                Ok(())
            } else {
                Err("reset_pending".into())
            };
        }
        // Commit the recovery intent in the same rename as the first destructive
        // change. No crash can leave cleared counters without a recovery record.
        data.pending_reset = Some(environment.to_owned());
        if !cuid.trim().is_empty() {
            data.reset_archive
                .entry(environment.to_owned())
                .or_default()
                .insert(cuid.to_owned(), count);
        }
        data.environments.remove(environment);
        self.write(&data)
    }

    // Called before the first WebView. Both effects are idempotent; if either
    // fails (or the final write fails), replay without touching the archive.
    pub fn recover_reset(
        &self,
        directory: &Path,
        reset_shortcuts: impl FnOnce() -> Result<(), String>,
    ) -> Result<bool, String> {
        let _transaction = self
            .transaction
            .lock()
            .map_err(|_| "counter_store_lock_poisoned")?;
        let mut data = self.read()?;
        if data.pending_reset.is_none() {
            return complete_pending_reset(directory).map_err(|e| e.to_string());
        }
        reset_shortcuts()?;
        clear_webkit_data(directory).map_err(|e| e.to_string())?;
        complete_pending_reset(directory).map_err(|e| e.to_string())?;
        data.pending_reset = None;
        self.write(&data)?;
        Ok(true)
    }

    fn read(&self) -> Result<CounterData, String> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(CounterData::default())
            }
            Err(error) => return Err(format!("counter_store_read_failed: {error}")),
        };
        let data: CounterData = serde_json::from_reader(file)
            .map_err(|error| format!("counter_store_invalid_json: {error}"))?;
        if data.version != 1 {
            return Err(format!(
                "counter_store_unsupported_version: {}",
                data.version
            ));
        }
        for (environment, entry) in &data.environments {
            validate_environment(environment)?;
            validate_count(entry.key_press)?;
            for (cuid, count) in &entry.cumulative {
                if cuid.trim().is_empty() {
                    return Err("counter_store_invalid_account".into());
                }
                validate_count(*count)?;
            }
            if let Some(cuid) = &entry.active_cuid {
                if !entry.cumulative.contains_key(cuid) {
                    return Err("counter_store_active_account_missing".into());
                }
            }
        }
        for (environment, archive) in &data.reset_archive {
            validate_environment(environment)?;
            for count in archive.values() {
                validate_count(*count)?;
            }
        }
        Ok(data)
    }

    fn write(&self, data: &CounterData) -> Result<(), String> {
        let directory = self
            .path
            .parent()
            .ok_or("counter_store_directory_missing")?;
        create_private_directory(directory)
            .map_err(|error| format!("counter_store_directory_failed: {error}"))?;
        let temporary = directory.join(format!(
            ".counters-{}-{}.tmp",
            std::process::id(),
            WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options
                .open(&temporary)
                .map_err(|error| format!("counter_store_write_failed: {error}"))?;
            serde_json::to_writer(&mut file, data)
                .map_err(|error| format!("counter_store_serialize_failed: {error}"))?;
            file.write_all(b"\n")
                .and_then(|_| file.sync_all())
                .map_err(|error| format!("counter_store_sync_failed: {error}"))?;
            #[cfg(test)]
            if self.fail_next_persist.swap(false, Ordering::Relaxed) {
                return Err("counter_store_write_failed: injected test failure".into());
            }
            fs::rename(&temporary, &self.path)
                .map_err(|error| format!("counter_store_replace_failed: {error}"))?;
            // The rename must survive power loss as well, or a reader (or the
            // exit-time flush) can still see the previous counters.
            File::open(directory)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| format!("counter_store_directory_sync_failed: {error}"))
        })();
        match result {
            Ok(()) => Ok(()),
            Err(original) => {
                if let Err(error) = fs::remove_file(&temporary) {
                    if error.kind() != io::ErrorKind::NotFound {
                        return Err(format!("{original}; counter_store_cleanup_failed: {error}"));
                    }
                }
                Err(original)
            }
        }
    }

    #[cfg(test)]
    fn fail_next_write(&self) {
        self.fail_next_persist.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn seed_reset_archive(&self, environment: &str, cuid: &str, count: u64) {
        let mut data = self.read().unwrap();
        data.reset_archive
            .entry(environment.to_owned())
            .or_default()
            .insert(cuid.to_owned(), count);
        self.write(&data).unwrap();
    }
}

fn reject_pending_save(data: &CounterData, environment: &str) -> Result<(), String> {
    if data.pending_reset.as_deref() == Some(environment) {
        return Err("reset_pending".into());
    }
    Ok(())
}

fn validate_environment(environment: &str) -> Result<(), String> {
    if environment.trim().is_empty() {
        Err("counter_environment_required".into())
    } else {
        Ok(())
    }
}

fn validate_count(count: u64) -> Result<(), String> {
    if count > MAX_SAFE_COUNT {
        Err("counter_exceeds_javascript_safe_integer".into())
    } else {
        Ok(())
    }
}

pub(crate) fn ensure_private_directory(path: &Path) -> io::Result<()> {
    create_private_directory(path)
}

fn create_private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    // `create` does not change the mode of an existing directory. Tauri/WebKit
    // may have created the app data directory with the login umask, so tighten
    // it explicitly for the token and counter files stored beneath it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Marker written before the app restarts for a local reset. WebKit's
/// `clear_all_browsing_data` is asynchronous and the live WebView can keep
/// writing caches, so the next process removes WebKit's files before it opens a
/// WebView instead of trusting the live clear to finish.
const PENDING_RESET_MARKER: &str = ".reset-pending";

/// Entries WebKitGTK writes directly beneath the app data directory. Only
/// WebKit-owned data belongs here: counters, logs and anything else the app
/// owns must survive a pending reset.
const WEBKIT_DATA_ENTRIES: &[&str] = &[
    "CacheStorage",
    "WebKitCache",
    "databases",
    "hsts-storage.sqlite",
    "localstorage",
    "mediakeys",
    "storage",
];

#[cfg(test)]
fn mark_reset_pending(directory: &Path) -> io::Result<()> {
    create_private_directory(directory)?;
    let path = directory.join(PENDING_RESET_MARKER);
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(b"pending\n")?;
    file.sync_all()
}

/// Remove WebKit data left behind by a local reset before any WebView exists.
/// Returns whether a reset was pending. The marker is removed last, so a
/// failure keeps the reset pending for the next startup.
pub(crate) fn complete_pending_reset(directory: &Path) -> io::Result<bool> {
    let marker = directory.join(PENDING_RESET_MARKER);
    match fs::symlink_metadata(&marker) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    clear_webkit_data(directory)?;
    fs::remove_file(&marker)?;
    Ok(true)
}

fn clear_webkit_data(directory: &Path) -> io::Result<()> {
    for name in WEBKIT_DATA_ENTRIES {
        let path = directory.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(&path)?,
            Ok(_) => fs::remove_file(&path)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[tauri::command]
pub fn load_key_press_count(
    store: tauri::State<'_, CounterStore>,
    environment: String,
) -> Result<u64, String> {
    store.load_key_press(&environment)
}

#[tauri::command]
pub fn save_key_press_count(
    store: tauri::State<'_, CounterStore>,
    count: u64,
    environment: String,
) -> Result<(), String> {
    store.save_key_press(&environment, count)
}

#[tauri::command]
pub fn load_cumulative_click_count(
    store: tauri::State<'_, CounterStore>,
    environment: String,
) -> Result<CumulativeClickCount, String> {
    store.load_cumulative(&environment)
}

#[tauri::command]
pub fn save_cumulative_click_count(
    store: tauri::State<'_, CounterStore>,
    count: u64,
    cuid: String,
    environment: String,
) -> Result<(), String> {
    store.save_cumulative(&environment, &cuid, count)
}

#[tauri::command]
pub fn load_reset_click_archive(
    store: tauri::State<'_, CounterStore>,
    environment: String,
    cuid: String,
) -> Result<u64, String> {
    store.load_reset_archive(&environment, &cuid)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "wuwatappo-counters-test-{}-{}",
                std::process::id(),
                WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn store(&self) -> CounterStore {
            CounterStore::new(self.0.join("counters.json"))
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn missing_store_returns_zero_with_requested_environment() {
        let directory = TestDirectory::new();
        let store = directory.store();
        assert_eq!(store.load_key_press("global-global-prod").unwrap(), 0);
        assert_eq!(
            store.load_cumulative("global-global-prod").unwrap(),
            CumulativeClickCount {
                count: 0,
                cuid: String::new(),
                environment: "global-global-prod".into()
            }
        );
    }

    #[test]
    fn counters_survive_reopen_and_force_zero() {
        let directory = TestDirectory::new();
        directory
            .store()
            .save_key_press("global-global-prod", 123)
            .unwrap();
        assert_eq!(
            directory
                .store()
                .load_key_press("global-global-prod")
                .unwrap(),
            123
        );
        directory
            .store()
            .save_key_press("global-global-prod", 0)
            .unwrap();
        assert_eq!(
            directory
                .store()
                .load_key_press("global-global-prod")
                .unwrap(),
            0
        );
    }

    #[test]
    fn environments_are_isolated_without_filename_interpolation() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store.save_key_press("global-global-prod", 20).unwrap();
        store.save_key_press("cn-prod", 30).unwrap();
        store.save_key_press("../literal-environment", 40).unwrap();
        assert_eq!(store.load_key_press("global-global-prod").unwrap(), 20);
        assert_eq!(store.load_key_press("cn-prod").unwrap(), 30);
        assert_eq!(store.load_key_press("../literal-environment").unwrap(), 40);
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }

    #[test]
    fn cumulative_counts_keep_separate_account_records() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store
            .save_cumulative("global-global-prod", "account-a", 100)
            .unwrap();
        store
            .save_cumulative("global-global-prod", "account-b", 200)
            .unwrap();
        let result = store.load_cumulative("global-global-prod").unwrap();
        assert_eq!(result.cuid, "account-b");
        assert_eq!(result.count, 200);
        let data = store.read().unwrap();
        assert_eq!(
            data.environments["global-global-prod"].cumulative["account-a"],
            100
        );
        assert_eq!(store.load_cumulative("cn-prod").unwrap().count, 0);
    }

    #[test]
    fn rejects_out_of_range_counts_without_replacing_valid_data() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store
            .save_key_press("global-global-prod", MAX_SAFE_COUNT)
            .unwrap();
        let original = fs::read(&store.path).unwrap();
        assert!(store
            .save_key_press("global-global-prod", MAX_SAFE_COUNT + 1)
            .is_err());
        assert!(store
            .save_cumulative("global-global-prod", "account-a", MAX_SAFE_COUNT + 1)
            .is_err());
        assert!(store
            .save_cumulative("global-global-prod", "  ", 1)
            .is_err());
        assert!(store.save_key_press("  ", 1).is_err());
        assert_eq!(fs::read(&store.path).unwrap(), original);
    }

    #[test]
    fn malformed_store_is_not_reset_by_a_save() {
        let directory = TestDirectory::new();
        let store = directory.store();
        fs::write(&store.path, b"{broken-json").unwrap();
        assert!(store
            .load_key_press("global-global-prod")
            .unwrap_err()
            .contains("invalid_json"));
        assert!(store.save_key_press("global-global-prod", 42).is_err());
        assert_eq!(fs::read(&store.path).unwrap(), b"{broken-json");
    }

    #[test]
    fn rejects_unknown_schema_and_inconsistent_account_records() {
        let directory = TestDirectory::new();
        let store = directory.store();
        fs::write(&store.path, r#"{"version":2,"environments":{}}"#).unwrap();
        assert!(store
            .load_key_press("env")
            .unwrap_err()
            .contains("unsupported_version"));
        fs::write(&store.path, r#"{"version":1,"environments":{"env":{"key_press":0,"active_cuid":"missing","cumulative":{}}}}"#).unwrap();
        assert!(store
            .load_cumulative("env")
            .unwrap_err()
            .contains("active_account_missing"));
    }

    #[test]
    fn persisted_values_use_a_private_atomic_file() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store
            .save_cumulative("global-global-prod", "account-a", MAX_SAFE_COUNT)
            .unwrap();
        let encoded =
            serde_json::to_value(store.load_cumulative("global-global-prod").unwrap()).unwrap();
        assert_eq!(encoded["environment"], "global-global-prod");
        assert_eq!(encoded["cuid"], "account-a");
        assert_eq!(encoded["count"].as_u64(), Some(MAX_SAFE_COUNT));
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&store.path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(&directory.0).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    #[test]
    fn reset_archive_survives_environment_reset() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store.save_key_press("cn-cn-prod", 42).unwrap();
        store
            .save_cumulative("cn-cn-prod", "account-a", 1200)
            .unwrap();
        store
            .archive_and_reset("cn-cn-prod", "account-a", 1300)
            .unwrap();
        assert_eq!(store.load_key_press("cn-cn-prod").unwrap(), 0);
        assert_eq!(store.load_cumulative("cn-cn-prod").unwrap().count, 0);
        assert_eq!(
            store.load_reset_archive("cn-cn-prod", "account-a").unwrap(),
            1300
        );
        assert_eq!(
            store.load_reset_archive("cn-cn-prod", "account-b").unwrap(),
            0
        );
        assert_eq!(store.load_reset_archive("cn-prod", "account-a").unwrap(), 0);
    }

    #[test]
    fn reset_archive_skips_anonymous_accounts_and_rejects_bad_counts() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store.archive_and_reset("cn-cn-prod", "  ", 10).unwrap();
        assert_eq!(store.load_reset_archive("cn-cn-prod", "  ").unwrap(), 0);
        assert!(store
            .archive_and_reset("cn-cn-prod", "account-a", MAX_SAFE_COUNT + 1)
            .is_err());
        assert!(store.archive_and_reset("", "account-a", 10).is_err());
    }

    #[test]
    fn legacy_store_without_reset_archive_still_loads() {
        let directory = TestDirectory::new();
        let store = directory.store();
        fs::write(
            &store.path,
            r#"{"version":1,"environments":{"env":{"key_press":7,"active_cuid":null,"cumulative":{}}}}"#,
        )
        .unwrap();
        assert_eq!(store.load_key_press("env").unwrap(), 7);
        assert_eq!(store.load_reset_archive("env", "account-a").unwrap(), 0);
    }

    #[test]
    fn archive_and_reset_clears_counters_and_archives_in_one_transaction() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store.save_key_press("cn-cn-prod", 42).unwrap();
        store.save_key_press("global-global-prod", 77).unwrap();
        store
            .save_cumulative("cn-cn-prod", "account-a", 1200)
            .unwrap();
        store
            .save_cumulative("cn-cn-prod", "account-b", 900)
            .unwrap();
        store
            .save_cumulative("global-global-prod", "account-a", 500)
            .unwrap();
        store.seed_reset_archive("cn-cn-prod", "account-a", 100);
        store.seed_reset_archive("cn-cn-prod", "account-b", 200);
        store.seed_reset_archive("global-global-prod", "account-a", 700);

        store
            .archive_and_reset("cn-cn-prod", "account-b", 1300)
            .unwrap();

        assert_eq!(store.load_key_press("cn-cn-prod").unwrap(), 0);
        assert_eq!(
            store.load_cumulative("cn-cn-prod").unwrap(),
            CumulativeClickCount {
                count: 0,
                cuid: String::new(),
                environment: "cn-cn-prod".into()
            }
        );
        assert_eq!(
            store.load_reset_archive("cn-cn-prod", "account-a").unwrap(),
            100
        );
        assert_eq!(
            store.load_reset_archive("cn-cn-prod", "account-b").unwrap(),
            1300
        );
        assert_eq!(
            store.load_reset_archive("cn-cn-prod", "account-c").unwrap(),
            0
        );

        // Another environment keeps its counters and archive untouched.
        assert_eq!(store.load_key_press("global-global-prod").unwrap(), 77);
        assert_eq!(
            store.load_cumulative("global-global-prod").unwrap(),
            CumulativeClickCount {
                count: 500,
                cuid: "account-a".into(),
                environment: "global-global-prod".into()
            }
        );
        assert_eq!(
            store
                .load_reset_archive("global-global-prod", "account-a")
                .unwrap(),
            700
        );

        // The single atomic replacement already holds the archive and the
        // cleared counters, and leaves no temporary file behind.
        let data = store.read().unwrap();
        assert!(!data.environments.contains_key("cn-cn-prod"));
        assert_eq!(data.reset_archive["cn-cn-prod"]["account-b"], 1300);
        assert_eq!(data.reset_archive["cn-cn-prod"].len(), 2);
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&store.path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn archive_and_reset_with_empty_cuid_clears_counters_without_archive_entry() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store.save_key_press("cn-cn-prod", 42).unwrap();
        store
            .save_cumulative("cn-cn-prod", "account-a", 1200)
            .unwrap();
        store.seed_reset_archive("cn-cn-prod", "account-a", 100);

        store.archive_and_reset("cn-cn-prod", "  ", 1300).unwrap();

        assert_eq!(store.load_key_press("cn-cn-prod").unwrap(), 0);
        assert_eq!(store.load_cumulative("cn-cn-prod").unwrap().count, 0);
        let data = store.read().unwrap();
        assert!(!data.environments.contains_key("cn-cn-prod"));
        assert_eq!(data.reset_archive["cn-cn-prod"]["account-a"], 100);
        assert_eq!(data.reset_archive["cn-cn-prod"].len(), 1);

        // An environment that never had an archive must not gain an empty one.
        store.recover_reset(&directory.0, || Ok(())).unwrap();
        store.save_key_press("cn-prod", 5).unwrap();
        store.archive_and_reset("cn-prod", "", 900).unwrap();
        assert_eq!(store.load_key_press("cn-prod").unwrap(), 0);
        let data = store.read().unwrap();
        assert!(!data.reset_archive.contains_key("cn-prod"));
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }

    #[test]
    fn archive_and_reset_rejects_invalid_input_without_touching_data() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store.save_key_press("cn-cn-prod", 42).unwrap();
        store
            .save_cumulative("cn-cn-prod", "account-a", 1200)
            .unwrap();
        let original = fs::read(&store.path).unwrap();

        assert!(store.archive_and_reset("", "account-a", 10).is_err());
        assert!(store.archive_and_reset("  ", "account-a", 10).is_err());
        assert!(store
            .archive_and_reset("cn-cn-prod", "account-a", MAX_SAFE_COUNT + 1)
            .is_err());
        assert_eq!(fs::read(&store.path).unwrap(), original);
        assert_eq!(store.load_key_press("cn-cn-prod").unwrap(), 42);
        assert_eq!(store.load_cumulative("cn-cn-prod").unwrap().count, 1200);
        assert_eq!(
            store.load_reset_archive("cn-cn-prod", "account-a").unwrap(),
            0
        );
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }

    #[test]
    fn archive_and_reset_leaves_store_untouched_when_persist_fails() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store.save_key_press("cn-cn-prod", 42).unwrap();
        store
            .save_cumulative("cn-cn-prod", "account-a", 1200)
            .unwrap();
        store.seed_reset_archive("cn-cn-prod", "account-a", 100);
        let original = fs::read(&store.path).unwrap();

        store.fail_next_write();
        let error = store
            .archive_and_reset("cn-cn-prod", "account-a", 1300)
            .unwrap_err();
        assert!(error.contains("counter_store_write_failed"), "{error}");
        assert_eq!(fs::read(&store.path).unwrap(), original);
        // The temporary file written before the injected failure is cleaned up.
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
        assert_eq!(store.load_key_press("cn-cn-prod").unwrap(), 42);
        assert_eq!(
            store.load_cumulative("cn-cn-prod").unwrap(),
            CumulativeClickCount {
                count: 1200,
                cuid: "account-a".into(),
                environment: "cn-cn-prod".into()
            }
        );
        assert_eq!(
            store.load_reset_archive("cn-cn-prod", "account-a").unwrap(),
            100
        );

        // Retrying the same transaction succeeds once persistence works again.
        store
            .archive_and_reset("cn-cn-prod", "account-a", 1300)
            .unwrap();
        assert_eq!(store.load_key_press("cn-cn-prod").unwrap(), 0);
        assert_eq!(
            store.load_reset_archive("cn-cn-prod", "account-a").unwrap(),
            1300
        );
    }

    #[test]
    fn reset_replays_after_shortcut_and_final_commit_failures_without_rearchiving() {
        let directory = TestDirectory::new();
        let store = directory.store();
        store.archive_and_reset("cn", "a", 123).unwrap();
        assert!(store.save_key_press("cn", 9).is_err());
        assert!(store.save_cumulative("cn", "a", 9).is_err());
        assert!(store
            .recover_reset(&directory.0, || Err("shortcut failure".into()))
            .is_err());
        let reopened = directory.store();
        reopened.archive_and_reset("cn", "a", 0).unwrap();
        fs::create_dir(directory.0.join("localstorage")).unwrap();
        reopened.fail_next_write();
        assert!(reopened.recover_reset(&directory.0, || Ok(())).is_err());
        assert!(!directory.0.join("localstorage").exists());
        let reopened = directory.store();
        assert!(reopened.recover_reset(&directory.0, || Ok(())).unwrap());
        assert!(!reopened.recover_reset(&directory.0, || panic!()).unwrap());
        assert_eq!(reopened.load_reset_archive("cn", "a").unwrap(), 123);
        reopened.save_key_press("cn", 1).unwrap();
    }

    #[test]
    fn pending_reset_removes_webkit_data_and_keeps_application_files() {
        let directory = TestDirectory::new();
        let root = &directory.0;
        fs::write(root.join("counters.json"), b"{}\n").unwrap();
        fs::create_dir_all(root.join("logs")).unwrap();
        fs::write(root.join("logs").join("app.log"), b"log\n").unwrap();
        for name in [
            "CacheStorage",
            "WebKitCache",
            "databases",
            "localstorage",
            "storage",
        ] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("stale"), b"stale\n").unwrap();
        }
        fs::write(root.join("hsts-storage.sqlite"), b"stale\n").unwrap();
        fs::write(root.join("mediakeys"), b"stale\n").unwrap();

        mark_reset_pending(root).unwrap();
        assert!(root.join(PENDING_RESET_MARKER).exists());
        assert!(complete_pending_reset(root).unwrap());

        assert!(!root.join(PENDING_RESET_MARKER).exists());
        for name in [
            "CacheStorage",
            "WebKitCache",
            "databases",
            "localstorage",
            "storage",
            "hsts-storage.sqlite",
            "mediakeys",
        ] {
            assert!(!root.join(name).exists(), "{name} should be removed");
        }
        assert!(root.join("counters.json").exists());
        assert!(root.join("logs").join("app.log").exists());
        assert!(!complete_pending_reset(root).unwrap());
    }
}
