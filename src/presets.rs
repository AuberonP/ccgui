// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! Persistent named-engine definitions.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::engine::EngineSetting;
use crate::game::{SideCfg, SideKind};

const FILE_VERSION: u32 = 1;
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineDefinition {
    pub label: String,
    pub command: String,
    pub threads: usize,
    pub negotiate_protocol: bool,
    pub gpu: Option<String>,
    pub startpos: bool,
    pub options: Vec<EngineSetting>,
    pub supports_stop: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetFile {
    version: u32,
    engines: Vec<EngineDefinition>,
}

impl Default for EngineDefinition {
    fn default() -> Self {
        Self {
            label: String::new(),
            command: String::new(),
            threads: 1,
            negotiate_protocol: false,
            gpu: None,
            startpos: false,
            options: Vec::new(),
            supports_stop: false,
        }
    }
}

impl EngineDefinition {
    pub fn from_side(cfg: &SideCfg) -> Result<Self, String> {
        if cfg.kind != SideKind::Engine {
            return Err("only engine configurations can be saved as presets".into());
        }
        let definition = Self {
            label: cfg.label.trim().to_string(),
            command: cfg.cmd.trim().to_string(),
            threads: cfg.threads,
            negotiate_protocol: cfg.negotiate_protocol,
            gpu: cfg.gpu.clone(),
            startpos: cfg.startpos,
            options: cfg.options.clone(),
            supports_stop: cfg.supports_stop,
        };
        validate(&[definition.clone()])?;
        Ok(definition)
    }

    pub fn apply_to(&self, cfg: &mut SideCfg) {
        cfg.kind = SideKind::Engine;
        cfg.label = self.label.clone();
        cfg.cmd = self.command.clone();
        cfg.threads = self.threads;
        cfg.negotiate_protocol = self.negotiate_protocol;
        cfg.gpu = self.gpu.clone();
        cfg.startpos = self.startpos;
        cfg.options = self.options.clone();
        cfg.supports_stop = self.supports_stop;
    }

    pub fn to_side(&self) -> SideCfg {
        let mut cfg = SideCfg {
            kind: SideKind::Engine,
            ..SideCfg::default()
        };
        self.apply_to(&mut cfg);
        cfg
    }
}

pub fn default_path() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .map(|path| path.join("ccai-gui").join("engines.json"))
            .ok_or_else(|| "APPDATA is not set".into())
    }
    #[cfg(not(windows))]
    {
        if let Some(config) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty())
        {
            return Ok(PathBuf::from(config).join("ccai-gui").join("engines.json"));
        }
        std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .map(|path| path.join(".config").join("ccai-gui").join("engines.json"))
            .ok_or_else(|| "HOME is not set".into())
    }
}

pub fn load(path: &Path) -> Result<Vec<EngineDefinition>, String> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let file: PresetFile =
        serde_json::from_slice(&data).map_err(|error| format!("{}: {error}", path.display()))?;
    if file.version != FILE_VERSION {
        return Err(format!(
            "{}: unsupported preset version {}",
            path.display(),
            file.version
        ));
    }
    validate(&file.engines).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(file.engines)
}

fn save_unlocked(path: &Path, engines: &[EngineDefinition]) -> Result<(), String> {
    validate(engines)?;
    let file = PresetFile {
        version: FILE_VERSION,
        engines: engines.to_vec(),
    };
    let mut data = serde_json::to_vec_pretty(&file)
        .map_err(|error| format!("could not encode engine presets: {error}"))?;
    data.push(b'\n');

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| format!("{}: invalid preset path", path.display()))?
        .to_string_lossy();
    let temp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|error| format!("{}: {error}", temp.display()))?;
        file.write_all(&data)
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("{}: {error}", temp.display()))?;
        drop(file);
        replace_file(&temp, path).map_err(|error| format!("{}: {error}", path.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

struct PresetLock(File);

impl PresetLock {
    fn acquire(path: &Path) -> Result<Self, String> {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        let name = path
            .file_name()
            .ok_or_else(|| format!("{}: invalid preset path", path.display()))?;
        let lock_path = path.with_file_name(format!("{}.lock", name.to_string_lossy()));
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| format!("{}: {error}", lock_path.display()))?;
        FileExt::lock_exclusive(&file)
            .map_err(|error| format!("{}: {error}", lock_path.display()))?;
        Ok(Self(file))
    }
}

impl Drop for PresetLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

pub fn save(path: &Path, engines: &[EngineDefinition]) -> Result<(), String> {
    let _lock = PresetLock::acquire(path)?;
    save_unlocked(path, engines)
}

pub fn append(path: &Path, engine: &EngineDefinition) -> Result<Vec<EngineDefinition>, String> {
    let _lock = PresetLock::acquire(path)?;
    let mut engines = load(path)?;
    engines.push(engine.clone());
    validate(&engines)?;
    save_unlocked(path, &engines)?;
    Ok(engines)
}

pub fn update(
    path: &Path,
    original: &EngineDefinition,
    updated: &EngineDefinition,
) -> Result<Vec<EngineDefinition>, String> {
    let _lock = PresetLock::acquire(path)?;
    let mut engines = load(path)?;
    let index = engines
        .iter()
        .position(|engine| engine == original)
        .ok_or_else(|| format!("engine preset {:?} was not found", original.label))?;
    engines[index] = updated.clone();
    validate(&engines)?;
    save_unlocked(path, &engines)?;
    Ok(engines)
}

#[cfg(windows)]
fn replace_file(temp: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }

    const REPLACE_EXISTING: u32 = 0x1;
    const WRITE_THROUGH: u32 = 0x8;
    let existing: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let replacement: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both pointers refer to live NUL-terminated UTF-16 buffers.
    let result = unsafe {
        MoveFileExW(
            existing.as_ptr(),
            replacement.as_ptr(),
            REPLACE_EXISTING | WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(temp: &Path, path: &Path) -> std::io::Result<()> {
    fs::rename(temp, path)
}

pub fn validate_for_ui(engine: &EngineDefinition) -> Result<(), String> {
    validate(std::slice::from_ref(engine))
}

fn validate(engines: &[EngineDefinition]) -> Result<(), String> {
    let mut names = HashSet::new();
    for engine in engines {
        let name = engine.label.trim();
        if name.is_empty() {
            return Err("engine preset names cannot be empty".into());
        }
        if engine.command.trim().is_empty() {
            return Err(format!("engine preset {name:?} has an empty command line"));
        }
        if engine.label.chars().any(char::is_control)
            || engine.command.chars().any(char::is_control)
            || engine
                .gpu
                .as_ref()
                .map(|value| value.chars().any(char::is_control))
                .unwrap_or(false)
        {
            return Err(format!(
                "engine preset {name:?} contains control characters"
            ));
        }
        for option in &engine.options {
            if option.name.trim().is_empty() {
                return Err(format!("engine preset {name:?} has an empty option name"));
            }
            if option.name.chars().any(char::is_control)
                || option.value.chars().any(char::is_control)
            {
                return Err(format!(
                    "engine preset {name:?} has an option containing control characters"
                ));
            }
        }
        if !names.insert(name) {
            return Err(format!("duplicate engine preset name {name:?}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::SearchMode;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "ccgui-presets-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn definition() -> EngineDefinition {
        EngineDefinition {
            label: "BortFish".into(),
            command: "\"C:\\engines\\my bot.exe\" --ccp".into(),
            threads: 4,
            negotiate_protocol: true,
            gpu: Some("0".into()),
            startpos: true,
            options: vec![EngineSetting {
                name: "UCI Chess960".into(),
                value: "true".into(),
            }],
            supports_stop: true,
        }
    }

    fn side() -> SideCfg {
        let mut cfg = definition().to_side();
        cfg.movetime_ms = 750;
        cfg.search = SearchMode::Depth(12);
        cfg.env = vec![("SESSION".into(), "not-persisted".into())];
        cfg.cwd = Some("not-persisted".into());
        cfg
    }

    #[test]
    fn missing_file_loads_no_presets() {
        let dir = TestDir::new();
        assert!(load(&dir.0.join("engines.json")).unwrap().is_empty());
    }

    #[test]
    fn round_trip_preserves_engine_definition_only() {
        let dir = TestDir::new();
        let path = dir.0.join("nested").join("engines.json");
        let expected = definition();
        save(&path, &[expected.clone()]).unwrap();
        assert_eq!(load(&path).unwrap(), vec![expected]);

        let json = fs::read_to_string(path).unwrap();
        assert!(!json.contains("not-persisted"));
        assert!(!json.contains("movetime_ms"));
        assert!(!json.contains("search"));
        assert!(!json.contains("env"));
        assert!(!json.contains("cwd"));
    }

    #[test]
    fn applying_definition_preserves_session_fields() {
        let mut cfg = side();
        let mut updated = definition();
        updated.threads = 8;
        updated.options[0].value = "false".into();
        updated.apply_to(&mut cfg);
        assert_eq!(cfg.movetime_ms, 750);
        assert_eq!(cfg.search, SearchMode::Depth(12));
        assert_eq!(cfg.env, side().env);
        assert_eq!(cfg.cwd, side().cwd);
        assert_eq!(cfg.threads, 8);
        assert_eq!(cfg.options[0].value, "false");
    }

    #[test]
    fn update_rejects_duplicate_names_without_replacing_the_file() {
        let dir = TestDir::new();
        let path = dir.0.join("engines.json");
        let first = definition();
        let mut second = definition();
        second.label = "Second".into();
        second.command = "second-engine".into();
        save(&path, &[first.clone(), second.clone()]).unwrap();
        let before = fs::read(&path).unwrap();

        let mut duplicate = second.clone();
        duplicate.label = first.label.clone();
        assert!(update(&path, &second, &duplicate).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(load(&path).unwrap(), vec![first, second]);
    }

    #[test]
    fn append_preserves_external_changes_and_rejects_invalid_files() {
        let dir = TestDir::new();
        let path = dir.0.join("engines.json");
        let first = definition();
        save(&path, &[first.clone()]).unwrap();
        let mut external = definition();
        external.label = "External".into();
        external.command = "external-engine".into();
        save(&path, &[first.clone(), external.clone()]).unwrap();

        let mut added = definition();
        added.label = "Added".into();
        added.command = "added-engine".into();
        let engines = append(&path, &added).unwrap();
        assert_eq!(engines, vec![first, external, added.clone()]);
        assert_eq!(load(&path).unwrap(), engines);

        fs::write(&path, b"not json").unwrap();
        let before = fs::read(&path).unwrap();
        assert!(append(&path, &added).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn updating_matches_original_definition_not_side_index() {
        let dir = TestDir::new();
        let path = dir.0.join("engines.json");
        let first = definition();
        let mut second = definition();
        second.label = "Second".into();
        second.command = "second-engine".into();
        save(&path, &[first.clone(), second.clone()]).unwrap();

        let mut updated = second.clone();
        updated.threads = 9;
        let engines = update(&path, &second, &updated).unwrap();
        assert_eq!(engines[0], first);
        assert_eq!(engines[1], updated);
        assert_eq!(load(&path).unwrap(), engines);
    }

    #[test]
    fn saving_twice_replaces_the_previous_file() {
        let dir = TestDir::new();
        let path = dir.0.join("engines.json");
        save(&path, &[definition()]).unwrap();
        let mut replacement = definition();
        replacement.label = "Replacement".into();
        save(&path, &[replacement]).unwrap();
        assert_eq!(load(&path).unwrap()[0].label, "Replacement");
        assert!(!fs::read_dir(&dir.0).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    #[test]
    fn preset_worker_process() {
        let Ok(path) = std::env::var("CCGUI_PRESET_WORKER") else {
            return;
        };
        let mut engine = definition();
        engine.label = std::env::var("CCGUI_PRESET_LABEL").unwrap();
        engine.command = format!("{} --ccp", engine.label);
        append(Path::new(&path), &engine).unwrap();
    }

    fn spawn_worker(path: &Path, label: &str) -> std::process::Child {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "presets::tests::preset_worker_process",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("CCGUI_PRESET_WORKER", path)
            .env("CCGUI_PRESET_LABEL", label)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    fn wait_worker(child: &mut std::process::Child) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "preset worker failed: {status}");
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "preset worker timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn preset_updates_wait_for_another_process() {
        let dir = TestDir::new();
        let path = dir.0.join("engines.json");
        save(&path, &[]).unwrap();
        let lock = PresetLock::acquire(&path).unwrap();
        let mut child = spawn_worker(&path, "Blocked");
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(
            child.try_wait().unwrap().is_none(),
            "worker ignored the preset lock"
        );
        drop(lock);
        wait_worker(&mut child);
        assert_eq!(load(&path).unwrap()[0].label, "Blocked");
    }

    #[test]
    fn concurrent_process_appends_preserve_every_preset() {
        let dir = TestDir::new();
        let path = dir.0.join("engines.json");
        save(&path, &[]).unwrap();
        let mut children: Vec<_> = (0..6)
            .map(|index| spawn_worker(&path, &format!("Engine {index}")))
            .collect();
        for child in &mut children {
            wait_worker(child);
        }
        let engines = load(&path).unwrap();
        assert_eq!(engines.len(), 6);
        for index in 0..6 {
            assert!(engines
                .iter()
                .any(|engine| engine.label == format!("Engine {index}")));
        }
    }

    #[test]
    fn malformed_unsupported_and_invalid_files_are_errors() {
        let dir = TestDir::new();
        let path = dir.0.join("engines.json");
        fs::write(&path, b"not json").unwrap();
        assert!(load(&path).is_err());
        fs::write(&path, br#"{"version":99,"engines":[]}"#).unwrap();
        assert!(load(&path)
            .unwrap_err()
            .contains("unsupported preset version"));

        assert!(save(&path, &[]).is_ok());
        let mut invalid = definition();
        invalid.label.clear();
        assert!(save(&path, &[invalid]).is_err());
        assert!(save(&path, &[definition(), definition()]).is_err());
        let mut injection = definition();
        injection.options[0].value = "true\nquit".into();
        assert!(save(&path, &[injection]).is_err());
    }
}
