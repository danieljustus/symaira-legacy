//! Native orchestration of explicitly selected Brain-owned source workers.
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;
use symbrain_core::exit;
use symbrain_managed::{
    SourceOrigin, format_io_error, go_json_string_bytes, install_source, installed_version,
    read_provenance,
};

#[path = "setup_source_build.rs"]
mod build;
#[path = "setup_source_layout.rs"]
mod layout;
#[path = "setup_source_process.rs"]
mod process;
#[path = "setup_source_temp.rs"]
mod temp;
#[path = "setup_source_text.rs"]
mod text;

#[derive(Clone, Copy)]
struct Spec {
    module: &'static str,
    binary: &'static str,
    darwin_only: bool,
}
#[cfg(any(target_os = "macos", test))]
const BROWSE_MODULE: &str = "browse";
#[cfg(any(target_os = "macos", test))]
const WEBKIT_HELPER_BINARY: &str = "symbrowse-webkit-helper";

const SPECS: [Spec; 3] = [
    Spec {
        module: "browse",
        binary: "symbrowse",
        darwin_only: false,
    },
    Spec {
        module: "operate",
        binary: "symoperate",
        darwin_only: true,
    },
    Spec {
        module: "scope",
        binary: "symscope",
        darwin_only: true,
    },
];

#[derive(Serialize)]
struct Report {
    bin_dir: Box<serde_json::value::RawValue>,
    root: Box<serde_json::value::RawValue>,
    results: Vec<ResultRow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<symbrain_managed::GoText>,
}

impl Report {
    fn new(bin_dir: &Path, root: &Path) -> Result<Self, serde_json::Error> {
        Ok(Self {
            bin_dir: go_json_string_bytes(&symbrain_core::config::os_bytes(bin_dir.as_os_str()))?,
            root: go_json_string_bytes(&symbrain_core::config::os_bytes(root.as_os_str()))?,
            results: Vec::new(),
            errors: Vec::new(),
        })
    }
}

#[derive(Serialize, Default)]
struct ResultRow {
    module: &'static str,
    binary: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    version: String,
    status: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    receiver_commit: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    binary_sha256: String,
    #[serde(skip_serializing_if = "symbrain_managed::GoText::is_empty")]
    error: symbrain_managed::GoText,
    /// Extra artifacts installed with this module. Additive (#1574): absent
    /// when empty, so the Linux and pre-existing rows stay byte-identical.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    artifacts: Vec<ArtifactRow>,
}

/// One supporting binary that a module installs beside its main worker.
#[derive(Serialize, Default)]
struct ArtifactRow {
    binary: &'static str,
    status: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    receiver_commit: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    binary_sha256: String,
    #[serde(skip_serializing_if = "symbrain_managed::GoText::is_empty")]
    error: symbrain_managed::GoText,
}

fn absolute(root: &OsStr) -> Result<PathBuf, String> {
    let root = Path::new(root);
    let joined = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(root)
    };
    Ok(super::config::lexical_clean(&joined))
}

fn select(modules: &[u8]) -> Result<Vec<Spec>, Vec<u8>> {
    // Go loads the configuration even when --modules overrides it, and a load
    // failure precedes every module diagnostic.
    let enabled = super::enabled_cores().map_err(|error| {
        let mut message = b"load config: ".to_vec();
        message.extend_from_slice(error.as_ref());
        message
    })?;
    let mut wanted: BTreeSet<Vec<u8>> = if modules.is_empty() {
        SPECS
            .iter()
            .filter(|spec| enabled.get(spec.binary).copied().unwrap_or(false))
            .map(|spec| spec.module.as_bytes().to_vec())
            .collect()
    } else {
        modules
            .split(|byte| *byte == b',')
            .map(text::trim_space)
            .filter(|name| !name.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    };
    if wanted.is_empty() {
        return Err(b"no modules selected: enable modules in config ([modules] browse/operate/scope) or pass --modules browse,operate,scope".to_vec());
    }
    let mut specs = Vec::new();
    for spec in SPECS {
        if wanted.remove(spec.module.as_bytes()) {
            specs.push(spec);
        }
    }
    if let Some(unknown) = wanted.first() {
        return Err(format!(
            "unknown module {} (known: browse, operate, scope)",
            symbrain_core::config::format_go_quoted_bytes(unknown)
        )
        .into_bytes());
    }
    Ok(specs)
}

pub(super) fn run(
    bin_dir: &Path,
    root: &OsStr,
    modules: &[u8],
    json: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let root = match absolute(root) {
        Ok(root) if root.is_dir() => root,
        Ok(root) => {
            let _ = stderr.write_all(b"symbrain setup --from-source: ");
            let _ = stderr.write_all(&symbrain_core::config::os_bytes(root.as_os_str()));
            let _ = stderr.write_all(b" is not a directory\n");
            return exit::USAGE;
        }
        Err(error) => return failed(stderr, &error, exit::USAGE),
    };
    let specs = match select(modules) {
        Ok(specs) => specs,
        Err(error) => return failed(stderr, &error, exit::USAGE),
    };
    let context = match process::Context::new() {
        Ok(context) => context,
        Err(error) => return failed(stderr, &error, exit::GENERIC),
    };
    let layout = match layout::prepare(&context) {
        Ok(layout) => layout,
        Err(error) => return failed(stderr, &error, exit::GENERIC),
    };
    let commit = match build::receiver_commit(&root, &context) {
        Ok(commit) => commit,
        Err(error) => return failed(stderr, &error, exit::GENERIC),
    };
    let mut report = match Report::new(bin_dir, &root) {
        Ok(report) => report,
        Err(error) => return failed(stderr, format!("encode JSON: {error}"), exit::GENERIC),
    };
    for spec in specs {
        let mut result = ResultRow {
            module: spec.module,
            binary: spec.binary,
            ..ResultRow::default()
        };
        if spec.darwin_only && !cfg!(target_os = "macos") {
            result.status = "skipped";
            result.error = "unsupported platform (darwin only)".into();
            if !json {
                let _ = writeln!(stdout, "  -  {} (unsupported platform)", spec.binary);
            }
            report.results.push(result);
            continue;
        }
        match install(&root, spec, bin_dir, &commit, &layout, &context) {
            Ok(installed) => {
                result.status = "installed";
                result.version = installed.version;
                result.source = "brain-source".into();
                result.receiver_commit.clone_from(&commit);
                result.binary_sha256 = installed.hash;
                result.artifacts = installed.artifacts;
                if !json {
                    print_installed(stdout, stderr, spec, &result, &commit);
                }
            }
            Err((error, build_error)) => {
                result.status = "error";
                // Go keeps the explanatory prefix in the row, but aggregates the underlying probe error.
                let aggregate = error
                    .as_ref()
                    .strip_prefix(b"installed but version probe failed: ")
                    .unwrap_or(error.as_ref());
                report.errors.push(
                    symbrain_managed::GoText::from(aggregate.to_vec())
                        .with_prefix(&format!("{}: ", spec.module)),
                );
                if !json && build_error {
                    let _ = write!(stderr, "  ✗  {}: ", spec.binary);
                    let _ = stderr.write_all(error.as_ref());
                    let _ = stderr.write_all(b"\n");
                }
                result.error = error;
            }
        }
        report.results.push(result);
    }
    if json {
        if let Err(error) = crate::stdio_output::write_json(&report, stdout) {
            return failed(
                stderr,
                format!("encode JSON: {}", crate::stdio_output::io_cause(&error)),
                exit::GENERIC,
            );
        }
    } else {
        let _ = stdout.write_all(b"\nInstalled to ");
        let _ = stdout.write_all(&symbrain_core::config::os_bytes(bin_dir.as_os_str()));
        let _ = stdout.write_all(b"\n");
    }
    if report.errors.is_empty() {
        exit::OK
    } else {
        exit::GENERIC
    }
}

/// Prints the human install line for one module and its supporting artifacts.
fn print_installed(
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    spec: Spec,
    result: &ResultRow,
    commit: &str,
) {
    let short = commit.get(..12).unwrap_or(commit);
    let _ = writeln!(
        stdout,
        "  ✓  {} {} (brain-source, {short})",
        spec.binary, result.version
    );
    print_artifacts(stdout, stderr, commit, &result.artifacts);
}

/// Prints installed supporting artifacts and warns about ones that could not
/// be installed, so a missing helper never looks like a silent success.
fn print_artifacts(
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    commit: &str,
    artifacts: &[ArtifactRow],
) {
    let short = commit.get(..12).unwrap_or(commit);
    for artifact in artifacts {
        if artifact.status == "installed" {
            let _ = writeln!(stdout, "  ✓  {} (brain-source, {short})", artifact.binary);
        } else {
            let _ = stderr.write_all(b"symbrain setup --from-source: warning: ");
            let _ = stderr.write_all(artifact.binary.as_bytes());
            let _ = stderr.write_all(b" was not installed: ");
            let _ = stderr.write_all(artifact.error.as_ref());
            let _ = stderr.write_all(
                b"; the browse worker still works without the webkit-helper engine. Install a Swift toolchain or build it with `swift build -c release --package-path brain/browse/webkit-helper` and set SYMBROWSE_WEBKIT_HELPER\n",
            );
        }
    }
}

struct Installed {
    version: String,
    hash: String,
    artifacts: Vec<ArtifactRow>,
}

fn install(
    root: &Path,
    spec: Spec,
    bin_dir: &Path,
    commit: &str,
    layout: &layout::Layout,
    context: &process::Context,
) -> Result<Installed, (symbrain_managed::GoText, bool)> {
    let parent = layout.temp.clone().unwrap_or_else(std::env::temp_dir);
    let temp = temp::stage(&parent).map_err(|error| (error, false))?;
    let (binary, builder) =
        build::build(root, spec, temp.path(), context).map_err(|error| (error, true))?;
    let data = std::fs::read(&binary).map_err(|error| {
        let is_directory = error.kind() == std::io::ErrorKind::IsADirectory
            || std::fs::metadata(&binary).is_ok_and(|metadata| metadata.is_dir());
        let operation = if is_directory { "read" } else { "open" };
        let detail = format_io_error(&error);
        (
            symbrain_managed::GoText::path(
                &format!("{operation} "),
                &binary,
                &format!(": {detail}"),
            ),
            false,
        )
    })?;
    install_source(
        bin_dir,
        spec.binary,
        &data,
        SourceOrigin {
            receiver_commit: commit,
            module_dir: spec.module,
            builder: &builder,
        },
    )
    .map_err(|error| (error.into_go_text(), false))?;
    let artifacts = install_artifacts(root, spec, bin_dir, commit, temp.path(), context);
    drop(temp);
    let version = installed_version(bin_dir, spec.binary).map_err(|error| {
        (
            error
                .into_go_text()
                .with_prefix("installed but version probe failed: "),
            false,
        )
    })?;
    let hash = read_provenance(bin_dir, spec.binary)
        .ok()
        .flatten()
        .map_or_else(String::new, |record| record.binary_sha256);
    Ok(Installed {
        version,
        hash,
        artifacts,
    })
}

/// Supporting artifacts a module installs beside its worker. Only the browse
/// module's `WebKit` helper exists, and only macOS builds it (#1574); Linux
/// installs nothing extra.
fn install_artifacts(
    root: &Path,
    spec: Spec,
    bin_dir: &Path,
    commit: &str,
    temp: &Path,
    context: &process::Context,
) -> Vec<ArtifactRow> {
    #[cfg(target_os = "macos")]
    {
        if spec.module == BROWSE_MODULE {
            return vec![install_helper_artifact(bin_dir, commit, || {
                build::webkit_helper(root, temp, context)
            })];
        }
    }
    let _ = (root, spec, bin_dir, commit, temp, context);
    Vec::new()
}

/// Installs one supporting artifact through the existing source writer.
///
/// The build step is injected so tests exercise installation, provenance and
/// the graceful failure row without a toolchain. A failed helper build leaves
/// the browse worker installed and reports `unavailable` on the artifact only.
#[cfg(any(target_os = "macos", test))]
fn install_helper_artifact(
    bin_dir: &Path,
    commit: &str,
    build: impl FnOnce() -> Result<(PathBuf, Vec<u8>), symbrain_managed::GoText>,
) -> ArtifactRow {
    let mut row = ArtifactRow {
        binary: WEBKIT_HELPER_BINARY,
        ..ArtifactRow::default()
    };
    let prepared = build().and_then(|(staged, builder)| {
        std::fs::read(&staged)
            .map(|bytes| (bytes, builder))
            .map_err(|error| {
                symbrain_managed::GoText::from(format!(
                    "read built binary {}: {}",
                    staged.display(),
                    symbrain_managed::format_io_error(&error)
                ))
            })
    });
    let (bytes, builder) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            row.status = "unavailable";
            row.error = error;
            return row;
        }
    };
    match install_source(
        bin_dir,
        WEBKIT_HELPER_BINARY,
        &bytes,
        SourceOrigin {
            receiver_commit: commit,
            module_dir: BROWSE_MODULE,
            builder: &builder,
        },
    ) {
        Ok(()) => {
            row.status = "installed";
            row.source = "brain-source".into();
            row.receiver_commit = commit.to_string();
            row.binary_sha256 = read_provenance(bin_dir, WEBKIT_HELPER_BINARY)
                .ok()
                .flatten()
                .map_or_else(String::new, |record| record.binary_sha256);
            row
        }
        Err(error) => {
            row.status = "unavailable";
            row.error = error.into_go_text();
            row
        }
    }
}

fn failed(stderr: &mut dyn Write, error: impl AsRef<[u8]>, code: u8) -> u8 {
    let _ = stderr.write_all(b"symbrain setup --from-source: ");
    let _ = stderr.write_all(error.as_ref());
    let _ = stderr.write_all(b"\n");
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn helper_artifact_is_installed_with_brain_source_provenance() {
        let managed = tempfile::tempdir().unwrap();
        let staged_dir = tempfile::tempdir().unwrap();
        let staged = staged_dir.path().join(WEBKIT_HELPER_BINARY);
        let payload = b"#!/bin/sh\nprintf 'helper\n'\n";
        std::fs::write(&staged, payload).unwrap();

        let row = install_helper_artifact(managed.path(), COMMIT, || {
            Ok((staged.clone(), b"Swift version 6.1".to_vec()))
        });

        assert_eq!(row.binary, WEBKIT_HELPER_BINARY);
        assert_eq!(row.status, "installed");
        assert_eq!(row.source, "brain-source");
        assert_eq!(row.receiver_commit, COMMIT);
        assert_eq!(row.binary_sha256.len(), 64);
        assert!(row.error.is_empty());
        let installed = managed.path().join(WEBKIT_HELPER_BINARY);
        assert_eq!(std::fs::read(&installed).unwrap(), payload);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                std::fs::metadata(&installed).unwrap().permissions().mode() & 0o111,
                0
            );
        }
        let record = read_provenance(managed.path(), WEBKIT_HELPER_BINARY)
            .unwrap()
            .expect("provenance sidecar");
        assert_eq!(record.source, "brain-source");
        assert_eq!(record.receiver_commit, COMMIT);
        assert_eq!(record.binary_sha256, row.binary_sha256);
        let sidecar = std::fs::read_to_string(
            managed
                .path()
                .join(format!("{WEBKIT_HELPER_BINARY}.provenance.json")),
        )
        .unwrap();
        assert!(sidecar.contains("\"module_dir\": \"browse\""), "{sidecar}");
        assert!(sidecar.contains("Swift version 6.1"), "{sidecar}");
    }

    #[test]
    fn helper_build_failure_degrades_without_failing_the_browse_install() {
        let managed = tempfile::tempdir().unwrap();
        let row = install_helper_artifact(managed.path(), COMMIT, || {
            Err("swift toolchain not found on PATH: exec: \"swift\": executable file not found in $PATH".into())
        });
        assert_eq!(row.binary, WEBKIT_HELPER_BINARY);
        assert_eq!(row.status, "unavailable");
        assert!(
            std::str::from_utf8(row.error.as_ref())
                .unwrap()
                .contains("swift toolchain not found")
        );
        assert_eq!(row.binary_sha256, "");
        assert!(!managed.path().join(WEBKIT_HELPER_BINARY).exists());
        assert!(
            !managed
                .path()
                .join(format!("{WEBKIT_HELPER_BINARY}.provenance.json"))
                .exists()
        );
    }

    #[test]
    fn browse_rows_omit_empty_artifacts_and_keep_existing_fields() {
        let without = ResultRow {
            module: "browse",
            binary: "symbrowse",
            status: "installed",
            ..ResultRow::default()
        };
        let json = serde_json::to_value(&without).unwrap();
        assert!(json.get("artifacts").is_none());
        assert_eq!(json["module"], "browse");
        assert_eq!(json["binary"], "symbrowse");
        assert_eq!(json["status"], "installed");

        let with = ResultRow {
            artifacts: vec![ArtifactRow {
                binary: WEBKIT_HELPER_BINARY,
                status: "installed",
                source: "brain-source".into(),
                ..ArtifactRow::default()
            }],
            ..without
        };
        let json = serde_json::to_value(&with).unwrap();
        assert_eq!(json["artifacts"][0]["binary"], WEBKIT_HELPER_BINARY);
        assert_eq!(json["artifacts"][0]["status"], "installed");
        assert_eq!(json["module"], "browse");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn helpers_are_not_built_on_linux() {
        let context = process::Context::new().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let artifacts = install_artifacts(
            managed.path(),
            SPECS[0],
            managed.path(),
            COMMIT,
            managed.path(),
            &context,
        );
        assert!(artifacts.is_empty());
        assert!(!managed.path().join(WEBKIT_HELPER_BINARY).exists());
    }
}
