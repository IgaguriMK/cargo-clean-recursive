use std::collections::HashSet;
use std::env::{args, current_dir};
use std::fs::read_dir;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;

use anyhow::{Context, Error, Result};
use clap::{Parser, ValueEnum};

const DEFAULT_SKIP_DIR_NAMES: [&str; 3] = [".git", ".rustup", ".cargo"];
const DEFAULT_CONCURRENCY_LIMIT: usize = 64;

fn main() -> Result<()> {
    let mut args = args().collect::<Vec<_>>();
    if args.get(1).map(String::as_str) == Some("clean-recursive") {
        args.remove(1);
    }
    let parsed_args = Args::parse_from(args);
    parsed_args.run()
}

#[derive(Debug, Parser)]
struct Args {
    /// Deletes documents
    #[clap(short, long)]
    doc: bool,

    /// Deletes release target
    #[clap(short = 'r', long)]
    release: bool,

    /// Display what would be deleted without actually deleting anything
    #[clap(short = 'n', long)]
    dry_run: bool,

    /// Recursive search depth limit
    #[clap(long, default_value_t = 64)]
    depth: usize,

    /// Skip scan directories with specified names. (if empty, '.git' '.rustup' '.cargo')
    #[clap(long)]
    skips: Option<Vec<String>>,

    /// How to handle IO errors.
    #[clap(long, default_value = "raise-unexpected")]
    io_error_handling: IoErrorHandling,

    /// Verbose mode
    #[clap(short = 'v', long)]
    verbose: bool,

    /// Maximum number of `cargo clean` processes to run at once [default: number of CPUs]
    #[clap(short = 'j', long, default_value_t = get_concurrency())]
    jobs: usize,

    /// Target directory
    path: Option<PathBuf>,
}

impl Args {
    fn run(&self) -> Result<()> {
        let delete_mode = DeleteMode {
            doc: self.doc,
            release: self.release,
            dry_run: self.dry_run,
        };

        let skips: HashSet<String> = if let Some(ref skips) = self.skips {
            skips.iter().cloned().collect()
        } else {
            let mut skips = HashSet::new();
            for n in DEFAULT_SKIP_DIR_NAMES {
                skips.insert(n.to_string());
            }
            skips
        };

        let depth = self.depth;

        let path = if let Some(path) = self.path.clone() {
            path
        } else {
            current_dir().context("getting current_dir")?
        };

        // Find every project first, then clean them with a bounded number of
        // concurrent `cargo clean` processes. Spawning one process per project
        // while scanning kept a pipe open for every project until the end and
        // failed with "Too many open files" on large trees under the default
        // macOS limit of 256 descriptors.
        let mut projects = Vec::new();

        process_dir(path, depth, &skips, self.io_error_handling, &mut projects)?;

        let clean_args = delete_mode.cargo_clean_args();
        let jobs = self.jobs;

        let mut sum = bytesize::ByteSize::b(0);

        // Sum up the space saved, in scan order.
        for (path, output) in run_cargo_clean(&projects, &clean_args, jobs) {
            let output = match output {
                Ok(output) => output,
                Err(e) => {
                    eprintln!("cleaning directory {}: {:#}", path.display(), e);
                    continue;
                }
            };

            // We only care if the command was successfully finished.
            // Cargo may fail to clean due to various reasons.
            //   (eg. too old format version of Cargo.toml, missing permission, etc.)
            // We don't care about them.
            if !output.status.success() {
                continue;
            }

            // cargo clean reports on stderr
            let output = String::from_utf8_lossy(&output.stderr);
            let output = output.trim();

            // If verbose mode is enabled, print the output.
            if self.verbose {
                eprintln!("==== {} ====\n{}", path.display(), output);
            }

            // Find cargo's summary line. Warnings (eg. about profiles in
            // non-root packages) or lock messages can come before it.
            //
            // Example cargo's output:
            //   Removed 2020 files, 986.5MiB total
            //   Summary 2020 files, 986.5MiB total   (with --dry-run)
            let summary = output
                .lines()
                .map(str::trim)
                .find(|line| line.starts_with("Removed ") || line.starts_with("Summary "));

            let summary = match summary {
                Some(summary) => summary,
                None => {
                    eprintln!(
                        "Failed to find the summary in cargo clean output for {}: {}",
                        path.display(),
                        output
                    );
                    continue;
                }
            };

            // If project is already clean, we don't need to parse size.
            if summary == "Removed 0 files" || summary == "Summary 0 files" {
                continue;
            }

            // upon a non-empty cargo clean, we find how much data was removed.
            // The 4th item is the data amount (eg 986.5MiB)
            let size = summary
                .split_whitespace()
                .nth(3)
                .map(bytesize::ByteSize::from_str);

            match size {
                Some(Ok(size)) => {
                    sum += size;
                }
                _ => {
                    eprintln!("Failed to parse size of cargo clean output: {}", summary);
                }
            }
        }

        if self.dry_run {
            eprintln!("Total space that will be saved: {sum}");
        } else {
            eprintln!("Total space saved: {sum}");
        }

        Ok(())
    }
}

fn process_dir(
    path: PathBuf,
    depth: usize,
    skips: &HashSet<String>,
    io_error_handling: IoErrorHandling,
    projects: &mut Vec<PathBuf>,
) -> Result<()> {
    if depth == 0 {
        return Ok(());
    }

    if let Some(Some(dir_name)) = path.file_name().map(|n| n.to_str()) {
        if skips.contains(dir_name) {
            return Ok(());
        }
    }

    if is_standalone_project(&path) {
        eprintln!("Checking {:?}", path);
        projects.push(path.clone());
    }

    let rd = match read_dir(&path)
        .handle_io_error(io_error_handling)
        .with_context(|| format!("reading directory {}", path.display()))?
    {
        ControlFlow::Continue(rd) => rd,
        ControlFlow::Break(()) => return Ok(()),
    };

    for entry in rd {
        let entry = match entry
            .handle_io_error(io_error_handling)
            .with_context(|| format!("reading directory entry {}", path.display()))?
        {
            ControlFlow::Continue(entry) => entry,
            ControlFlow::Break(()) => continue,
        };

        if entry.file_type()?.is_dir() {
            if let Err(e) = process_dir(entry.path(), depth - 1, skips, io_error_handling, projects)
            {
                eprintln!("{:#}", e);
            }
        }
    }

    Ok(())
}

fn is_standalone_project(path: &Path) -> bool {
    let is_cargo_dir = path.join("Cargo.toml").is_file();
    // Don't attempt to clean workspace members, affects --dry-run estimation.
    let is_standalone = path.join("Cargo.lock").is_file();
    is_cargo_dir && is_standalone
}

/// Runs `cargo clean` in every project with at most `jobs` processes at a
/// time, and returns each project's result in the order of `projects`.
fn run_cargo_clean(
    projects: &[PathBuf],
    args: &[&str],
    jobs: usize,
) -> Vec<(PathBuf, Result<Output>)> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(projects.len()));

    thread::scope(|scope| {
        for _ in 0..jobs.min(projects.len()) {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let path = match projects.get(index) {
                    Some(path) => path,
                    None => break,
                };
                let output = Command::new("cargo")
                    .arg("clean")
                    .args(args)
                    .current_dir(path)
                    .stdin(process::Stdio::null())
                    .stdout(process::Stdio::null())
                    .stderr(process::Stdio::piped())
                    .output()
                    .context("failed to run `cargo clean`");
                results
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((index, output));
            });
        }
    });

    let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    results.sort_by_key(|(index, _)| *index);
    results
        .into_iter()
        .map(|(index, output)| (projects[index].clone(), output))
        .collect()
}

#[derive(Debug, Clone, Copy)]
struct DeleteMode {
    doc: bool,
    release: bool,
    dry_run: bool,
}

impl DeleteMode {
    fn cargo_clean_args(self) -> Vec<&'static str> {
        let mut args = Vec::new();
        if self.release {
            args.push("--release");
        }
        if self.doc {
            args.push("--doc");
        }
        if self.dry_run {
            args.push("--dry-run");
        }
        args
    }
}

/// How to handle IO errors.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum IoErrorHandling {
    /// Ignore All IO errors.
    Ignore,

    /// Show only unexpected IO errors.
    ///
    /// For examples, "Permission denied" is an expected error.
    /// It may occur when the program tries to read a file that
    /// the user doesn't have permission to read.
    RaiseUnexpected,

    /// Print all IO errors.
    RaiseAll,
}

trait IoErrorHandlingExt<T> {
    fn handle_io_error(self, handling: IoErrorHandling) -> Result<ControlFlow<(), T>>;
}

impl<T> IoErrorHandlingExt<T> for std::result::Result<T, std::io::Error> {
    fn handle_io_error(self, handling: IoErrorHandling) -> Result<ControlFlow<(), T>> {
        match self {
            Ok(v) => Ok(ControlFlow::Continue(v)),
            Err(e) => match handling {
                IoErrorHandling::Ignore => Ok(ControlFlow::Break(())),
                IoErrorHandling::RaiseUnexpected => match e.kind() {
                    ErrorKind::PermissionDenied => Ok(ControlFlow::Break(())),
                    _ => Err(Error::from(e)),
                },
                IoErrorHandling::RaiseAll => Err(Error::from(e)),
            },
        }
    }
}

fn get_concurrency() -> usize {
    // Limit concurrency by CPU parallelism
    let cpu_parallelism = thread::available_parallelism().map_or(1, |n| n.get());

    // Limit concurrency by FD limit
    let fd_limit = (get_fd_limit() / 2).max(1);

    // Take the smaller of the two
    cpu_parallelism.min(fd_limit)
}

#[cfg(unix)]
fn get_fd_limit() -> usize {
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();

        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return DEFAULT_CONCURRENCY_LIMIT;
        }

        limit.rlim_cur.min(limit.rlim_max) as usize
    }
}

#[cfg(not(unix))]
fn get_fd_limit() -> usize {
    DEFAULT_CONCURRENCY_LIMIT
}
