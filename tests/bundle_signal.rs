//! CLI signal behavior around bundle writes and batch progress.
#![cfg(unix)]

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const FIXTURE: &[u8] = include_bytes!("../examples/first-success/design.fig");
const UNRELATED_PART: &str = ".figlens-999999999-0.part";
const IMAGE: &str = "bundle-signal-slow-image";
const IMAGE_SIDE: u32 = 1400;
const FIG: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/examples/first-success/design.fig"
);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let mut next = 0u32;
        loop {
            let mut path = std::env::temp_dir();
            path.push(format!("figlens-{name}-{}-{next}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => next += 1,
                Err(error) => panic!("{}: {error}", path.display()),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A copy of the public fixture with one large incompressible image fill and two top-level
/// frames, so writing a bundle ZIP takes long enough to observe its `.part` file.
fn write_slow_fixture(path: &Path) {
    use figlens::Document;
    use kiwi_schema::{Fields, Value};

    let doc = Document::from_bytes(FIXTURE, "first-success").expect("public fixture");
    let schema = {
        use kiwi_schema::{Def, DefKind, Field, Schema};
        let mut defs = Schema::decode(&doc.schema.encode())
            .expect("fixture schema")
            .defs;
        let blend = defs.len() as i32;
        let pos = defs
            .iter()
            .position(|def| def.name == "NodeChange")
            .unwrap();
        let Def {
            name,
            kind,
            mut fields,
            ..
        } = defs.remove(pos);
        let value = fields.iter().map(|field| field.value).max().unwrap_or(0) + 1;
        fields.push(Field {
            name: "blendMode".into(),
            type_id: blend,
            is_array: false,
            value,
        });
        defs.insert(pos, Def::new(name, kind, fields));
        defs.push(Def::new(
            "BlendMode".into(),
            DefKind::Enum,
            ["PASS_THROUGH", "NORMAL", "MULTIPLY"]
                .into_iter()
                .enumerate()
                .map(|(value, name)| Field {
                    name: name.into(),
                    type_id: 0,
                    is_array: false,
                    value: value as u32,
                })
                .collect(),
        ));
        Schema::new(defs)
    };
    let message = doc.message().expect("public fixture message");
    let mut nodes = match message.get("nodeChanges").expect("nodeChanges").clone() {
        Value::Array(nodes) => nodes,
        _ => panic!("nodeChanges is not an array"),
    };
    let blobs = message.get("blobs").expect("blobs").clone();
    let guid = |id: u32| {
        Value::Object(
            "GUID",
            Fields::from([("sessionID", Value::UInt(0)), ("localID", Value::UInt(id))]),
        )
    };
    let image_paint = || {
        Value::Array(vec![Value::Object(
            "Paint",
            Fields::from([
                ("type", Value::Enum("PaintType", "IMAGE")),
                (
                    "image",
                    Value::Object(
                        "Image",
                        Fields::from([("hash", Value::String(IMAGE.into()))]),
                    ),
                ),
            ]),
        )])
    };
    let size = |side: f32| {
        Value::Object(
            "Point",
            Fields::from([("x", Value::Float(side)), ("y", Value::Float(side))]),
        )
    };
    let parent = |parent: u32, position: &str| {
        Value::Object(
            "ParentIndex",
            Fields::from([
                ("guid", guid(parent)),
                ("position", Value::String(position.into())),
            ]),
        )
    };
    nodes.push(Value::Object(
        "NodeChange",
        Fields::from([
            ("guid", guid(99)),
            ("type", Value::Enum("NodeType", "RECTANGLE")),
            ("name", Value::String("Slow image".into())),
            ("parentIndex", parent(1, "a")),
            ("size", size(16.0)),
            ("fillPaints", image_paint()),
            ("blendMode", Value::Enum("BlendMode", "MULTIPLY")),
        ]),
    ));
    nodes.push(Value::Object(
        "NodeChange",
        Fields::from([
            ("guid", guid(50)),
            ("type", Value::Enum("NodeType", "FRAME")),
            ("name", Value::String("Second frame".into())),
            ("parentIndex", parent(10, "b")),
            ("size", size(32.0)),
        ]),
    ));
    nodes.push(Value::Object(
        "NodeChange",
        Fields::from([
            ("guid", guid(51)),
            ("type", Value::Enum("NodeType", "RECTANGLE")),
            ("name", Value::String("Second image".into())),
            ("parentIndex", parent(50, "a")),
            ("size", size(16.0)),
            ("fillPaints", image_paint()),
        ]),
    ));
    let message = Value::Object(
        "Message",
        Fields::from([("nodeChanges", Value::Array(nodes)), ("blobs", blobs)]),
    );

    let mut canvas = b"fig-kiwi".to_vec();
    canvas.extend(doc.version.to_le_bytes());
    for bytes in [schema.encode(), message.encode(&schema)] {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&bytes).unwrap();
        let chunk = encoder.finish().unwrap();
        canvas.extend((chunk.len() as u32).to_le_bytes());
        canvas.extend(chunk);
    }

    let mut pixels = vec![0u8; (IMAGE_SIDE * IMAGE_SIDE * 3) as usize];
    let mut state: u32 = 0x1234_5678;
    for byte in &mut pixels {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = state as u8;
    }
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, IMAGE_SIDE, IMAGE_SIDE);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&pixels).unwrap();
    }

    let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("canvas.fig", options).unwrap();
    zip.write_all(&canvas).unwrap();
    zip.start_file(format!("images/{IMAGE}"), options).unwrap();
    zip.write_all(&png).unwrap();
    zip.finish().unwrap();
}

fn part_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".figlens-") && name.ends_with(".part"))
        .collect();
    names.sort();
    names
}

fn own_parts(dir: &Path) -> Vec<String> {
    part_names(dir)
        .into_iter()
        .filter(|name| name != UNRELATED_PART)
        .collect()
}

fn wait_for_part(child: &mut Child, out_dir: &Path, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(name) = own_parts(out_dir).into_iter().next() {
            return name;
        }
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!("figlens exited ({status}) before a bundle .part appeared; stderr: {stderr}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for a bundle .part file"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn progress_lines(raw: &[u8]) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(raw)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[cfg(debug_assertions)]
#[test]
fn a_real_sigint_during_asset_rendering_preserves_old_output() {
    let dir = TempDir::new("bundle-signal-assets");
    let fig = dir.0.join("slow.fig");
    let out_dir = dir.0.join("out");
    let tmp_dir = dir.0.join("tmp");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();
    write_slow_fixture(&fig);
    let out = out_dir.join("bundle.zip");
    std::fs::write(&out, b"old bundle").unwrap();
    let hold = dir.0.join("hold");
    std::fs::write(&hold, b"").unwrap();
    let reached = dir.0.join("hold.reached");

    let mut child = Command::new(env!("CARGO_BIN_EXE_figlens"))
        .arg("bundle")
        .arg(&fig)
        .arg("0:1")
        .arg(&out)
        .env("TMPDIR", &tmp_dir)
        .env(
            "FIGLENS_TEST_HOLD",
            format!("bundle-composite:{}", hold.display()),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if reached.exists() {
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!("figlens exited ({status}) before rendering assets; stderr: {stderr}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for asset rendering to start"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    assert_eq!(sent, 0, "kill(SIGINT) failed");
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        child.try_wait().unwrap().is_none(),
        "the first SIGINT must be caught while assets render"
    );
    std::fs::remove_file(&hold).unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.signal(),
        Some(libc::SIGINT),
        "status {:?}, stderr: {stderr}",
        output.status
    );
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(std::fs::read(&out).unwrap(), b"old bundle");
    assert!(
        part_names(&out_dir).is_empty(),
        "{:?}",
        part_names(&out_dir)
    );
}

#[test]
fn a_real_sigint_during_zip_writing_removes_only_the_own_part() {
    let dir = TempDir::new("bundle-signal");
    let fig = dir.0.join("slow.fig");
    let out_dir = dir.0.join("out");
    let tmp_dir = dir.0.join("tmp");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();
    write_slow_fixture(&fig);
    let out = out_dir.join("bundle.zip");
    std::fs::write(&out, b"old bundle").unwrap();
    let bystander = out_dir.join("bystander.txt");
    std::fs::write(&bystander, b"keep").unwrap();
    let unrelated = out_dir.join(UNRELATED_PART);
    std::fs::write(&unrelated, b"another writer").unwrap();
    let temp_bystander = tmp_dir.join("keep.tmp");
    std::fs::write(&temp_bystander, b"keep").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_figlens"))
        .arg("bundle")
        .arg(&fig)
        .arg("0:1")
        .arg(&out)
        .env("TMPDIR", &tmp_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_part(&mut child, &out_dir, Duration::from_secs(120));

    // SAFETY: `child` is our direct child and still running; SIGINT has its default or caught
    // disposition, and only the child process is targeted.
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    assert_eq!(sent, 0, "kill(SIGINT) failed");
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.signal(),
        Some(libc::SIGINT),
        "expected the caught signal to be re-raised; status {:?}, stderr: {stderr}",
        output.status
    );
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(std::fs::read(&out).unwrap(), b"old bundle");
    assert_eq!(std::fs::read(&bystander).unwrap(), b"keep");
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"another writer");
    assert_eq!(part_names(&out_dir), vec![UNRELATED_PART.to_owned()]);
    let mut temp_entries: Vec<String> = std::fs::read_dir(&tmp_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    temp_entries.sort();
    assert_eq!(temp_entries, vec!["keep.tmp".to_owned()]);
}

#[test]
fn inherited_ignored_signals_are_preserved() {
    let dir = TempDir::new("bundle-signal-ignored");
    let fig = dir.0.join("slow.fig");
    write_slow_fixture(&fig);
    let out_dir = dir.0.join("out");
    let tmp_dir = dir.0.join("tmp");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let out = out_dir.join("bundle.zip");
    for signal in [libc::SIGINT, libc::SIGTERM] {
        std::fs::write(&out, b"old bundle").unwrap();
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("trap '' INT TERM; exec \"$@\"")
            .arg("sh")
            .arg(env!("CARGO_BIN_EXE_figlens"))
            .arg("bundle")
            .arg(&fig)
            .arg("0:1")
            .arg(&out)
            .env("TMPDIR", &tmp_dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        wait_for_part(&mut child, &out_dir, Duration::from_secs(120));
        let sent = unsafe { libc::kill(child.id() as i32, signal) };
        assert_eq!(sent, 0, "kill({signal}) failed");
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "ignored signal {signal} aborted the bundle: {:?}, stderr: {stderr}",
            output.status
        );
        assert!(stderr.is_empty(), "{stderr}");
        assert!(own_parts(&out_dir).is_empty());
        let mut archive = zip::ZipArchive::new(File::open(&out).unwrap()).unwrap();
        assert!(archive.by_name("manifest.json").is_ok());
        let lines = progress_lines(&output.stdout);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0]["warnings"].is_array(), "{:?}", lines[0]);
    }
}

#[test]
fn cancelled_batch_reports_unstarted_frames_without_starting_them() {
    let dir = TempDir::new("bundle-signal-batch");
    let fig = dir.0.join("slow.fig");
    write_slow_fixture(&fig);
    let out_dir = dir.0.join("out");
    let tmp_dir = dir.0.join("tmp");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let old = b"old frame";
    std::fs::write(out_dir.join("0-1.zip"), old).unwrap();
    let bystander = out_dir.join("bystander.txt");
    std::fs::write(&bystander, b"keep").unwrap();
    let unrelated = out_dir.join(UNRELATED_PART);
    std::fs::write(&unrelated, b"another writer").unwrap();
    let list = dir.0.join("frames.txt");
    std::fs::write(&list, "0:1\n0:50\n0:51\n0:52\n").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_figlens"))
        .args([
            "bundle",
            fig.to_str().unwrap(),
            "--frames",
            list.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--jobs",
            "1",
        ])
        .env("TMPDIR", &tmp_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_part(&mut child, &out_dir, Duration::from_secs(120));
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    assert_eq!(sent, 0, "kill(SIGINT) failed");
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.signal(),
        Some(libc::SIGINT),
        "status {:?}, stderr: {stderr}",
        output.status
    );
    assert!(stderr.is_empty(), "{stderr}");
    let lines = progress_lines(&output.stdout);
    assert_eq!(
        lines.len(),
        4,
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let started = lines
        .iter()
        .find(|line| line["nodeId"] == "0:1")
        .expect("started frame line");
    assert_eq!(started["error"], "bundle interrupted", "{started}");
    for id in ["0:50", "0:51", "0:52"] {
        let unstarted = lines
            .iter()
            .find(|line| line["nodeId"] == id)
            .unwrap_or_else(|| panic!("unstarted frame line for {id}"));
        assert_eq!(
            unstarted["error"], "bundle batch interrupted",
            "{unstarted}"
        );
        assert!(unstarted.get("path").is_none(), "{unstarted}");
    }
    assert_eq!(std::fs::read(out_dir.join("0-1.zip")).unwrap(), old);
    for id in ["0-50.zip", "0-51.zip", "0-52.zip"] {
        assert!(!out_dir.join(id).exists(), "{id} should not exist");
    }
    assert_eq!(std::fs::read(&bystander).unwrap(), b"keep");
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"another writer");
    assert_eq!(part_names(&out_dir), vec![UNRELATED_PART.to_owned()]);
}

#[test]
fn closed_stdout_batch_still_publishes_valid_frames() {
    let dir = TempDir::new("bundle-signal-epipe");
    let out_dir = dir.0.join("out");
    let tmp_dir = dir.0.join("tmp");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let list = dir.0.join("frames.txt");
    std::fs::write(&list, "0:1\n0:999\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_figlens"))
        .args([
            "bundle",
            FIG,
            "--frames",
            list.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--jobs",
            "2",
        ])
        .env("TMPDIR", &tmp_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    let mut archive = zip::ZipArchive::new(File::open(out_dir.join("0-1.zip")).unwrap()).unwrap();
    assert!(archive.by_name("manifest.json").is_ok());
    assert!(!out_dir.join("0-999.zip").exists());
    assert!(part_names(&out_dir).is_empty());
}

#[cfg(target_os = "linux")]
fn pipe_bytes(read: &std::process::ChildStdout) -> Option<usize> {
    use std::os::fd::AsRawFd;
    let mut bytes: libc::c_int = 0;
    let result = unsafe {
        libc::ioctl(
            read.as_raw_fd(),
            libc::FIONREAD,
            &mut bytes as *mut libc::c_int,
        )
    };
    (result == 0 && bytes >= 0).then_some(bytes as usize)
}

#[cfg(target_os = "linux")]
fn pipe_writer_wchan(pid: u32) -> bool {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return false;
    };
    tasks.flatten().any(|task| {
        std::fs::read_to_string(task.path().join("wchan"))
            .is_ok_and(|wchan| wchan.contains("pipe_write"))
    })
}

#[cfg(target_os = "linux")]
fn wait_stdout_blocked(child: &mut Child, stdout: &std::process::ChildStdout) {
    const QUIET: Duration = Duration::from_millis(250);
    let start = Instant::now();
    let mut last_bytes = None;
    let mut quiet_since = None;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("figlens exited before stdout filled the pipe: {status:?}");
        }
        let now = Instant::now();
        match pipe_bytes(stdout) {
            Some(bytes) if bytes > 0 => {
                if last_bytes == Some(bytes) {
                    let since = *quiet_since.get_or_insert(now);
                    if now.duration_since(since) >= QUIET {
                        return;
                    }
                } else {
                    last_bytes = Some(bytes);
                    quiet_since = Some(now);
                }
            }
            _ => {
                last_bytes = None;
                quiet_since = None;
            }
        }
        if pipe_writer_wchan(child.id()) {
            return;
        }
        if start.elapsed() >= Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timed out waiting for progress output to block on the pipe");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
fn wait_bounded(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if start.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn interrupted_batch_with_stalled_stdout_exits_bounded_and_cleans_up() {
    let dir = TempDir::new("bundle-signal-stall-batch");
    let out_dir = dir.0.join("out");
    let tmp_dir = dir.0.join("tmp");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let old = b"old frame";
    std::fs::write(out_dir.join("0-1.zip"), old).unwrap();
    let bystander = out_dir.join("bystander.txt");
    std::fs::write(&bystander, b"keep").unwrap();
    let unrelated = out_dir.join(UNRELATED_PART);
    std::fs::write(&unrelated, b"another writer").unwrap();
    let ids: Vec<String> = (0..1000)
        .map(|i| format!("0:{}{i:04}", "9".repeat(400)))
        .collect();
    let list = dir.0.join("frames.txt");
    std::fs::write(&list, ids.join("\n") + "\n").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_figlens"))
        .args([
            "bundle",
            FIG,
            "--frames",
            list.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--jobs",
            "4",
        ])
        .env("TMPDIR", &tmp_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    wait_stdout_blocked(&mut child, &stdout);
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    assert_eq!(sent, 0, "kill(SIGINT) failed");
    let status = wait_bounded(&mut child, Duration::from_secs(5)).unwrap_or_else(|| {
        let _ = child.kill();
        let _ = child.wait();
        panic!("batch stayed alive after SIGINT with stalled stdout")
    });
    drop(stdout);
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(
        status.signal(),
        Some(libc::SIGINT),
        "status {status:?}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(std::fs::read(out_dir.join("0-1.zip")).unwrap(), old);
    assert_eq!(std::fs::read(&bystander).unwrap(), b"keep");
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"another writer");
    assert_eq!(part_names(&out_dir), vec![UNRELATED_PART.to_owned()]);
    let mut temp_entries: Vec<String> = std::fs::read_dir(&tmp_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    temp_entries.sort();
    assert!(temp_entries.is_empty(), "{temp_entries:?}");
}

#[cfg(target_os = "linux")]
fn full_pipe() -> (File, File) {
    use std::os::fd::FromRawFd;

    let mut fds = [0 as libc::c_int; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let capacity = unsafe { libc::fcntl(fds[0], libc::F_GETPIPE_SZ) };
    assert!(capacity >= 4096, "F_GETPIPE_SZ: {capacity}");
    let fill = vec![b'x'; capacity as usize];
    let mut written = 0usize;
    while written < fill.len() {
        let n = unsafe {
            libc::write(
                fds[1],
                fill[written..].as_ptr() as *const libc::c_void,
                fill.len() - written,
            )
        };
        if n < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            panic!("pipe fill failed: {error}");
        }
        written += n as usize;
    }
    unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
}

#[cfg(target_os = "linux")]
#[test]
fn a_single_signal_ends_a_single_bundle_blocked_on_stdout() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let dir = TempDir::new(&format!("bundle-signal-stall-single-{signal}"));
        let out_dir = dir.0.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        let out = out_dir.join("bundle.zip");
        std::fs::write(&out, b"old").unwrap();
        let (read, write) = full_pipe();
        let mut child = Command::new(env!("CARGO_BIN_EXE_figlens"))
            .args(["bundle", FIG, "0:1", out.to_str().unwrap()])
            .stdin(Stdio::null())
            .stdout(Stdio::from(write))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if std::fs::metadata(&out).is_ok_and(|metadata| metadata.len() > 3) {
                break;
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("bundle exited before blocking on stdout: {status:?}");
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for publication"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        let status = wait_bounded(&mut child, Duration::from_secs(5)).unwrap_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            panic!("blocked bundle stayed alive after signal {signal}")
        });
        assert_eq!(status.signal(), Some(signal), "status {status:?}");
        assert!(own_parts(&out_dir).is_empty());
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(stderr.is_empty(), "{stderr}");
        drop(read);
    }
}

#[cfg(all(target_os = "linux", debug_assertions))]
#[test]
fn a_second_sigint_ends_a_bundle_that_is_still_rendering() {
    let dir = TempDir::new("bundle-signal-second");
    let fig = dir.0.join("slow.fig");
    write_slow_fixture(&fig);
    let hold = dir.0.join("hold");
    std::fs::write(&hold, b"").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_figlens"))
        .arg("bundle")
        .arg(&fig)
        .arg("0:1")
        .arg(dir.0.join("bundle.zip"))
        .env(
            "FIGLENS_TEST_HOLD",
            format!("bundle-composite:{}", hold.display()),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while !dir.0.join("hold.reached").exists() {
        assert!(Instant::now() < deadline, "timed out waiting for the hold");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The hold file still exists, so only a repeated signal can end the run. Signals sent before
    // the first was handled count as one, so send until it ends.
    let mut status = None;
    for sent in 1..=100 {
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
        status = wait_bounded(&mut child, Duration::from_millis(50));
        if status.is_some() {
            assert!(sent > 1, "the first SIGINT ended the bundle");
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(status.and_then(|s| s.signal()), Some(libc::SIGINT));
}

#[cfg(target_os = "linux")]
#[test]
fn inherited_ignored_signals_stay_ignored_while_a_written_bundle_waits_on_stdout() {
    let dir = TempDir::new("bundle-signal-ignored-stall");
    let out = dir.0.join("bundle.zip");
    let (mut read, write) = full_pipe();
    let mut child = Command::new("sh")
        .args(["-c", "trap '' INT TERM; exec \"$@\"", "sh"])
        .arg(env!("CARGO_BIN_EXE_figlens"))
        .args(["bundle", FIG, "0:1", out.to_str().unwrap()])
        .stdin(Stdio::null())
        .stdout(Stdio::from(write))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !out.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for publication"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(100));
    for signal in [libc::SIGINT, libc::SIGTERM] {
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
    }
    let mut printed = Vec::new();
    read.read_to_end(&mut printed).unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}");
    let line = String::from_utf8_lossy(&printed);
    assert!(line.contains(r#""nodeId":"0:1""#), "no result line");
}

#[cfg(target_os = "linux")]
#[test]
fn interrupted_batch_with_full_stdout_and_stderr_exits_bounded() {
    let dir = TempDir::new("bundle-signal-stall-full");
    let out_dir = dir.0.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let list = dir.0.join("frames.txt");
    std::fs::write(&list, "0:999\n").unwrap();
    let (read, write) = full_pipe();
    let stderr_write = write.try_clone().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_figlens"))
        .args([
            "bundle",
            FIG,
            "--frames",
            list.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--jobs",
            "1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(write))
        .stderr(Stdio::from(stderr_write))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !pipe_writer_wchan(child.id()) {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("figlens exited before filling the shared pipe: {status:?}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for batch output to block on the shared pipe"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let status = wait_bounded(&mut child, Duration::from_secs(5)).unwrap_or_else(|| {
        let _ = child.kill();
        let _ = child.wait();
        panic!("batch stayed alive after SIGINT with full stdout and stderr")
    });
    assert_eq!(status.signal(), Some(libc::SIGINT), "status {status:?}");
    drop(read);
}

#[cfg(target_os = "linux")]
#[test]
fn bundle_batch_stdout_error_is_not_swallowed() {
    let dir = TempDir::new("bundle-signal-dev-full");
    let out_dir = dir.0.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let list = dir.0.join("frames.txt");
    std::fs::write(&list, "0:1\n").unwrap();
    let full = File::create("/dev/full").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_figlens"))
        .args([
            "bundle",
            FIG,
            "--frames",
            list.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--jobs",
            "1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(full))
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "status {:?}, stderr: {stderr}",
        output.status
    );
    assert!(stderr.contains("No space left on device"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn interrupted_bundle_stops_a_shell_loop() {
    let dir = TempDir::new("bundle-signal-loop");
    let fig = dir.0.join("slow.fig");
    write_slow_fixture(&fig);
    let out_dir = dir.0.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let marker = dir.0.join("marker.txt");
    let script = r#"for i in 1 2; do "$1" bundle "$2" 0:1 "$3/$i.zip" >/dev/null 2>/dev/null; echo "done-$i" >> "$4"; done; echo finished >> "$4""#;
    let mut child = Command::new("bash")
        .arg("-c")
        .arg(script)
        .arg("bash")
        .arg(env!("CARGO_BIN_EXE_figlens"))
        .arg(&fig)
        .arg(&out_dir)
        .arg(&marker)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    wait_for_part(&mut child, &out_dir, Duration::from_secs(120));
    // A terminal's Ctrl-C reaches the foreground process group (bash and its current bundle).
    // SAFETY: the negative pid targets only the child group created by process_group(0).
    assert_eq!(unsafe { libc::kill(-(child.id() as i32), libc::SIGINT) }, 0);
    let status = wait_bounded(&mut child, Duration::from_secs(10)).unwrap_or_else(|| {
        let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
        panic!("shell loop did not stop after the interrupted bundle")
    });
    assert!(!status.success(), "{status:?}");
    let contents = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(!contents.contains("finished"), "{contents}");
    assert!(!out_dir.join("2.zip").exists());
}
