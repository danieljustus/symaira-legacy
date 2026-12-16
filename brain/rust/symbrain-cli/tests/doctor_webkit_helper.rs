//! `symbrain doctor` reports the `WebKit` helper that `setup --from-source`
//! installs beside the browse worker (#1574).
#![cfg(unix)]

#[path = "../../test-support/coverage.rs"]
mod coverage;
#[path = "../../test-support/spawn_retrying_busy.rs"]
mod spawn_retrying_busy;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

struct Fixture {
    root: TempDir,
    home: PathBuf,
    bin: PathBuf,
    empty_path: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().expect("temporary doctor root");
        let home = root.path().join("home");
        let bin = home.join(".symaira/bin");
        let empty_path = root.path().join("empty-path");
        for path in [
            &home,
            &bin,
            &empty_path,
            &root.path().join("config"),
            &root.path().join("data"),
            &root.path().join("cache"),
            &root.path().join("project"),
        ] {
            fs::create_dir_all(path).expect("create isolated doctor root");
        }
        Self {
            root,
            home,
            bin,
            empty_path,
        }
    }

    fn install_source(&self, binary: &str, module_dir: &str, script: &str) {
        let path = self.bin.join(binary);
        // `doctor` inspects these files; a fork in another test thread must not
        // inherit the write descriptor (ETXTBSY on Linux).
        {
            let _exec = spawn_retrying_busy::write_lock();
            symbrain_managed::install_source(
                &self.bin,
                binary,
                script.as_bytes(),
                symbrain_managed::SourceOrigin {
                    receiver_commit: "0123456789abcdef0123456789abcdef01234567",
                    module_dir,
                    builder: b"fixture-builder",
                },
            )
            .expect("install source fixture");
        }
        assert!(path.is_file(), "{}", path.display());
    }

    fn command(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_symbrain"));
        command
            .env_clear()
            .envs(coverage::profile_environment())
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("XDG_CONFIG_HOME", self.root.path().join("config"))
            .env("XDG_DATA_HOME", self.root.path().join("data"))
            .env("XDG_CACHE_HOME", self.root.path().join("cache"))
            .env("PATH", &self.empty_path)
            .env("LANG", "C.UTF-8")
            .env("LC_ALL", "C.UTF-8")
            .env("TZ", "UTC")
            .current_dir(self.root.path().join("project"))
            .args(args);
        spawn_retrying_busy::output(&mut command)
    }

    fn report(&self) -> Value {
        let output = self.command(&["doctor", "--json"]);
        assert!(
            output.status.success(),
            "doctor stderr: {:?}",
            output.stderr
        );
        serde_json::from_slice(&output.stdout).expect("doctor JSON")
    }
}

#[test]
fn doctor_reports_the_webkit_helper_beside_the_browse_worker() {
    let fixture = Fixture::new();
    fixture.install_source("symbrowse", "browse", "#!/bin/sh\nexit 0\n");
    fixture.install_source("symbrowse-webkit-helper", "browse", "#!/bin/sh\nexit 0\n");

    let report = fixture.report();
    let modules = report["managed_modules"]
        .as_array()
        .expect("module entries");
    assert_eq!(modules.len(), 1, "{modules:?}");
    assert_eq!(modules[0]["module"], "browse");
    assert_eq!(modules[0]["binary"], "symbrowse");
    assert_eq!(modules[0]["installed"], true);
    let helper = &modules[0]["helper"];
    assert_eq!(helper["binary"], "symbrowse-webkit-helper");
    assert_eq!(helper["installed"], true);
    let path = fixture.bin.join("symbrowse-webkit-helper");
    assert_eq!(helper["path"], path.display().to_string());
    assert_eq!(helper["provenance"]["source"], "brain-source");
    assert_eq!(helper["provenance"]["module_dir"], "browse");
    assert_eq!(helper["provenance"]["binary"], "symbrowse-webkit-helper");
    assert_eq!(helper["provenance"]["builder"], "fixture-builder");
    assert!(
        helper["provenance"]["binary_sha256"]
            .as_str()
            .is_some_and(|hash| hash.len() == 64),
        "{helper}"
    );

    let human = fixture.command(&["doctor"]);
    assert!(human.status.success(), "{:?}", human.stderr);
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(
        text.contains("symbrowse-webkit-helper")
            && text.contains(path.to_str().expect("utf-8 path")),
        "{text}"
    );
}

#[test]
fn doctor_omits_the_helper_field_without_an_installed_helper() {
    let fixture = Fixture::new();
    fixture.install_source("symbrowse", "browse", "#!/bin/sh\nexit 0\n");

    let report = fixture.report();
    let modules = report["managed_modules"]
        .as_array()
        .expect("module entries");
    assert_eq!(modules.len(), 1, "{modules:?}");
    assert!(
        modules[0].get("helper").is_none(),
        "absent helper must stay out of the recorded shape: {:?}",
        modules[0]
    );
}

#[test]
fn doctor_reports_a_stale_helper_sidecar_without_refusing_the_row() {
    let fixture = Fixture::new();
    fixture.install_source("symbrowse", "browse", "#!/bin/sh\nexit 0\n");
    fixture.install_source("symbrowse-webkit-helper", "browse", "#!/bin/sh\nexit 0\n");
    fs::write(
        fixture.bin.join("symbrowse-webkit-helper"),
        b"#!/bin/sh\nexit 1\n",
    )
    .expect("replace helper payload");

    let report = fixture.report();
    let helper = &report["managed_modules"][0]["helper"];
    assert_eq!(helper["binary"], "symbrowse-webkit-helper");
    assert_eq!(helper["provenance_stale"], true, "{helper}");
    let provenance = &helper["provenance"];
    assert_eq!(provenance["source"], "brain-source");
    assert_ne!(
        provenance,
        &json!({}),
        "the recorded provenance stays visible for the stale warning"
    );
}
