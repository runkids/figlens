//! Process tests for `figlens::semantic`: this binary is also the fake model child it starts
//! (`__child <mode>`), with deterministic bag-of-characters vectors and no model. Modes: `ok`,
//! `nan`, `dim`, `hang` (never answers), `deaf` (never reads a request) and
//! `grandchild=<file>` (starts a sleeper and writes its pid).

#[path = "../src/test_support.rs"]
#[allow(dead_code)]
mod test_support;

use figlens::search::visual::QueryImage;
use figlens::semantic::profile;
use figlens::semantic::{
    self, Kind, MAX_BATCH, MAX_IMAGES, MAX_TEXT_BYTES, Mode, Profile, Runtime, Stop,
};
use resvg::tiny_skia::Pixmap;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const DIM: usize = 8;

fn child(mode: &str) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(file) = mode.strip_prefix("grandchild=") {
        let sleeper = std::process::Command::new("sleep").arg("60").spawn()?;
        std::fs::write(file, sleeper.id().to_string())?;
    }
    if mode == "deaf" {
        println!("{}", json!({"protocol": semantic::PROTOCOL, "dim": DIM}));
        std::thread::sleep(Duration::from_secs(3600));
    }
    // A vision child: one vector per image; `image-hang` never answers, `image-fail` reports a
    // model error, and `image-nan` and `image-dim` answer like `nan` and `dim`.
    if mode.starts_with("image") {
        return semantic::serve_images(&image_hello(), |images| {
            if mode == "image-hang" {
                std::thread::sleep(Duration::from_secs(3600));
            }
            if mode == "image-fail" {
                return Err("the model failed".into());
            }
            Ok(images
                .iter()
                .map(|_| bag("a", mode.trim_start_matches("image-")))
                .collect())
        });
    }
    semantic::serve(&hello(), |_, texts| {
        if mode == "hang" {
            std::thread::sleep(Duration::from_secs(3600));
        }
        Ok(texts.iter().map(|t| bag(t, mode)).collect())
    })
}

fn hello() -> serde_json::Value {
    json!({"protocol": semantic::PROTOCOL, "dim": DIM, "model": "fake"})
}

fn image_hello() -> serde_json::Value {
    json!({"protocol": semantic::PROTOCOL, "dim": DIM, "model": "fake", "modality": "image"})
}

/// The deterministic bag-of-characters vector of `t`.
fn bag(t: &str, mode: &str) -> Vec<f32> {
    let mut v = vec![0f32; if mode == "dim" { DIM + 1 } else { DIM }];
    for c in t.chars() {
        v[c as usize % DIM] += 1.0;
    }
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter_mut()
        .for_each(|x| *x = if mode == "nan" { f32::NAN } else { *x / n });
    v
}

/// `__model-worker <dir> <jobId>`, as a configured profile's runtime runs an embed job: the
/// library worker with the fake embedder. `SEMANTIC_EMBED_LOG` gets one line per model load and
/// per batch; `SEMANTIC_CHILD_PIDS` gets this process's pid.
fn model_worker(dir: &str, job: &str) -> bool {
    if let Ok(pids) = std::env::var("SEMANTIC_CHILD_PIDS") {
        std::fs::write(Path::new(&pids).join(std::process::id().to_string()), "").unwrap();
    }
    let log = |line: String| {
        if let Ok(file) = std::env::var("SEMANTIC_EMBED_LOG") {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)
                .unwrap();
            writeln!(f, "{line}").unwrap();
        }
    };
    let report = figlens::workspace::model::run_embed_worker(Path::new(dir), job, |_| {
        log("load".into());
        let embed: figlens::workspace::model::Embed = Box::new(move |texts: &[String]| {
            log(format!("batch {}", texts.len()));
            if std::env::var_os("SEMANTIC_EMBED_FAIL").is_some() {
                return Err("transient runtime failure".into());
            }
            Ok(texts.iter().map(|t| bag(t, "ok")).collect())
        });
        Ok((hello(), embed))
    });
    println!("{report}");
    !report["error"].is_object()
}

/// `__visual-worker <dir> <jobId>`, as a configured vision profile's runtime runs a visual
/// job: the library worker with a fake image embedder, logging and recording pids like
/// `model_worker`.
fn visual_worker(dir: &str, job: &str) -> bool {
    if let Ok(pids) = std::env::var("SEMANTIC_CHILD_PIDS") {
        std::fs::write(Path::new(&pids).join(std::process::id().to_string()), "").unwrap();
    }
    let log = |line: String| {
        if let Ok(file) = std::env::var("SEMANTIC_EMBED_LOG") {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)
                .unwrap();
            writeln!(f, "{line}").unwrap();
        }
    };
    let report = figlens::workspace::visual_job::run_visual_worker(Path::new(dir), job, |_| {
        if std::env::var_os("SEMANTIC_EMBED_FAIL").is_some() {
            return Err("the vision runtime is missing".into());
        }
        log("load".into());
        let embed: figlens::workspace::visual_job::EmbedImages = Box::new(move |images| {
            log(format!("batch {}", images.len()));
            Ok(images.iter().map(|_| bag("a", "ok")).collect())
        });
        Ok((image_hello(), embed))
    });
    println!("{report}");
    !report["error"].is_object()
}

fn start(mode: &str) -> Runtime {
    let exe = std::env::current_exe().unwrap();
    Runtime::start(
        &exe,
        &[Path::new("__child"), Path::new(mode)],
        &AtomicBool::new(false),
    )
    .unwrap()
}

fn texts(t: &[&str]) -> Vec<String> {
    t.iter().map(|s| s.to_string()).collect()
}

fn after(ms: u64) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        flag.store(true, Ordering::Relaxed);
    });
    cancel
}

fn runtime_embeds_and_keeps_serving_after_a_refusal() {
    let mut rt = start("ok");
    let no = AtomicBool::new(false);
    assert!(matches!(
        rt.embed(Kind::Passage, &texts(&[""]), &no),
        Err(Stop::Refused(_))
    ));
    let v = rt.embed(Kind::Query, &texts(&["a", "ab"]), &no).unwrap();
    assert_eq!((v.len(), v[0].len()), (2, DIM));
    rt.stop();
}

fn runtime_refuses_non_finite_or_wrong_dimension_vectors() {
    for mode in ["nan", "dim"] {
        let mut rt = start(mode);
        let got = rt.embed(Kind::Passage, &texts(&["a"]), &AtomicBool::new(false));
        assert!(
            matches!(got, Err(Stop::Refused(_) | Stop::Failed(_))),
            "{mode}: {got:?}"
        );
    }
}

fn cancel_kills_a_hung_child_and_waits_for_it() {
    let mut rt = start("hang");
    let begun = Instant::now();
    let got = rt.embed(Kind::Query, &texts(&["a"]), &after(200));
    assert!(matches!(got, Err(Stop::Cancelled)), "{got:?}");
    assert!(begun.elapsed() < Duration::from_millis(700));
    assert!(!rt.alive());
}

fn cancel_stops_a_child_that_never_reads_a_full_batch() {
    let mut rt = start("deaf");
    // Far more than a pipe buffer, so the write itself blocks.
    let full = vec!["字".repeat(MAX_TEXT_BYTES / 3); MAX_BATCH];
    let begun = Instant::now();
    let got = rt.embed(Kind::Passage, &full, &after(200));
    assert!(matches!(got, Err(Stop::Cancelled)), "{got:?}");
    assert!(begun.elapsed() < Duration::from_millis(700));
    assert!(!rt.alive());
}

fn image(shade: u8) -> QueryImage {
    let mut p = Pixmap::new(16, 16).unwrap();
    p.fill(resvg::tiny_skia::Color::from_rgba8(
        shade,
        0,
        255 - shade,
        255,
    ));
    QueryImage::from_pixmap(&p, None).unwrap()
}

fn runtime_embeds_images_and_refuses_bad_batches() {
    let mut rt = start("image");
    let no = AtomicBool::new(false);
    for batch in [vec![], (0..=MAX_IMAGES as u8).map(image).collect()] {
        assert!(matches!(
            rt.embed_images(&batch, &no),
            Err(Stop::Refused(_))
        ));
    }
    // A text request is refused and the vision child keeps serving.
    assert!(matches!(
        rt.embed(Kind::Query, &texts(&["a"]), &no),
        Err(Stop::Refused(_))
    ));
    let v = rt.embed_images(&[image(0), image(200)], &no).unwrap();
    assert_eq!((v.len(), v[0].len()), (2, DIM));
    rt.stop();
}

fn runtime_refuses_non_finite_or_wrong_dimension_image_vectors() {
    for mode in ["image-nan", "image-dim"] {
        let mut rt = start(mode);
        let got = rt.embed_images(&[image(3)], &AtomicBool::new(false));
        assert!(
            matches!(got, Err(Stop::Refused(_) | Stop::Failed(_))),
            "{mode}: {got:?}"
        );
    }
}

/// A model error is transient, not a refusal of the input: the child keeps serving.
fn an_image_model_failure_is_not_a_refusal() {
    let mut rt = start("image-fail");
    let got = rt.embed_images(&[image(4)], &AtomicBool::new(false));
    assert!(matches!(got, Err(Stop::Failed(_))), "{got:?}");
    assert!(rt.alive());
    rt.stop();
}

fn a_text_child_refuses_images_and_keeps_serving() {
    let mut rt = start("ok");
    let no = AtomicBool::new(false);
    assert!(matches!(
        rt.embed_images(&[image(9)], &no),
        Err(Stop::Refused(_))
    ));
    assert_eq!(rt.embed(Kind::Query, &texts(&["a"]), &no).unwrap().len(), 1);
    rt.stop();
}

fn cancel_kills_a_hung_vision_child() {
    let mut rt = start("image-hang");
    let begun = Instant::now();
    let got = rt.embed_images(&[image(1)], &after(200));
    assert!(matches!(got, Err(Stop::Cancelled)), "{got:?}");
    assert!(begun.elapsed() < Duration::from_millis(700));
    assert!(!rt.alive());
}

/// Semantic search takes the first text profile and visual search the first image one,
/// whatever their order; a record from before visual profiles is text.
fn each_search_selects_only_its_own_modality() {
    let dir = test_support::TestDir::new();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe {
        std::env::set_var(
            "XDG_CONFIG_HOME",
            std::path::absolute(dir.join("")).unwrap().join("config"),
        )
    };
    let storage = figlens::workspace::storage(None).unwrap();
    let record = |name: &str, modality: Option<&str>| {
        let mut r =
            json!({"name": name, "profileId": name, "model": "m", "runtime": "r", "dim": DIM});
        if let Some(m) = modality {
            r["modality"] = json!(m);
        }
        r
    };
    let both = json!({"version": 1, "profiles": [record("siglip-base", Some("image")), record("bge-m3", None), record("gone", None)]});
    storage.update_models(|_| Ok(both)).unwrap();
    let id = |p: Option<Profile>| p.map(|p| p.id);
    // Rewritten through a profile change, image records move to their own key: a figlens that
    // predates them reads "profiles" only, and finds just the text one.
    profile::remove(&storage, "gone").unwrap();
    storage
        .update_models(|record| {
            let record = record.unwrap();
            assert_eq!(record["profiles"].as_array().map(Vec::len), Some(1));
            assert_eq!(record["visualProfiles"][0]["name"], "siglip-base");
            Ok(record)
        })
        .unwrap();
    assert_eq!(
        id(profile::active(&storage).unwrap()),
        Some("bge-m3".into())
    );
    assert_eq!(
        id(profile::active_visual(&storage).unwrap()),
        Some("siglip-base".into())
    );
    storage
        .update_models(|_| {
            Ok(json!({"version": 1, "profiles": [record("siglip-base", Some("image"))]}))
        })
        .unwrap();
    assert_eq!(id(profile::active(&storage).unwrap()), None);
}

/// The real pinned SigLIP child, only when `FIGLENS_SIGLIP_DIR` names a local copy and
/// `FIGLENS_EMBED_BIN` the built `figlens-embed`: its vectors through the wire match the model
/// run in this process on the same rasters. Not a retrieval-quality check.
#[cfg(feature = "embed")]
fn a_pinned_siglip_child_matches_the_in_process_model() {
    let (Some(dir), Some(exe)) = (
        std::env::var_os("FIGLENS_SIGLIP_DIR"),
        std::env::var_os("FIGLENS_EMBED_BIN"),
    ) else {
        println!("skipped: set FIGLENS_SIGLIP_DIR and FIGLENS_EMBED_BIN");
        return;
    };
    let (dir, exe, no) = (
        PathBuf::from(dir),
        PathBuf::from(exe),
        AtomicBool::new(false),
    );
    let p = Profile::probe(
        &exe,
        &dir,
        profile::known("siglip-base").unwrap().files,
        &no,
    )
    .unwrap();
    assert_eq!(
        (p.dim, p.contract["modality"].as_str()),
        (768, Some("image"))
    );
    let images = [image(0), image(200)];
    // A cold start (re-hash the pinned files, start the child, load the model) is what each
    // switch between a text and an image profile costs in the one warm slot.
    let begun = Instant::now();
    let child = profile::with_runtime(&p, &no, |rt| rt.embed_images(&images, &no)).unwrap();
    let cold = begun.elapsed();
    let begun = Instant::now();
    profile::with_runtime(&p, &no, |rt| rt.embed_images(&images, &no)).unwrap();
    println!(
        "siglip cold start + 2 images {cold:?}; warm 2 images {:?}",
        begun.elapsed()
    );
    let direct = figlens::search::visual::model::Model::load(&dir)
        .unwrap()
        .embed(&images)
        .unwrap();
    let diff = child
        .iter()
        .flatten()
        .zip(direct.iter().flatten())
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    println!("siglip child vs in-process: max |diff| {diff:e}");
    assert!(diff < 1e-5, "{diff}");
}

/// A fake vision profile (this binary in an image mode) in the config root `indexed` set, so
/// a workspace search embeds query images with it. Returns its profile id.
fn configured_vision(dir: &test_support::TestDir) -> String {
    let storage = figlens::workspace::storage(None).unwrap();
    let (model, files) = model_in(dir, "vision-model", "vision");
    let files: &'static [(&str, &str)] = Box::leak(
        files
            .into_iter()
            .map(|(n, d)| (n, &*Box::leak(d.into_boxed_str())))
            .collect(),
    );
    let k = profile::Known {
        name: "fake-vision",
        model: "fake",
        revision: "0",
        license: "MIT",
        modality: "image",
        files,
    };
    // Configure starts the child once for its contract; it must answer as a vision child.
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_CHILD_MODE", "image") };
    let exe = std::env::current_exe().unwrap();
    let out =
        profile::configure(&storage, &k, &model, Some(&exe), &AtomicBool::new(false)).unwrap();
    unsafe { std::env::remove_var("SEMANTIC_CHILD_MODE") };
    out["configured"]["profileId"].as_str().unwrap().to_owned()
}

/// Flat-color units of nodes 0:1 and 0:2 in `fig`'s published document generation, a ready
/// hash layer and, under `profile`, a ready vision layer of the given vectors.
fn visual_layers(fig: &Path, profile: &str, units: [([u8; 3], Vec<f32>); 2]) {
    let status = cli(&["index", "status", "--file", fig.to_str().unwrap()]);
    let conn = rusqlite::Connection::open(status["paths"]["database"].as_str().unwrap()).unwrap();
    let gen_id: i64 = conn
        .query_row("SELECT gen FROM published WHERE scope = '0:0'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let policy = figlens::workspace::visual::POLICY;
    for (node, (rgb, vector)) in ["0:1", "0:2"].into_iter().zip(units) {
        let rid: u32 = conn
            .query_row(
                "SELECT rid FROM records WHERE gen = ?1 AND node_id = ?2",
                rusqlite::params![gen_id, node],
                |r| r.get(0),
            )
            .unwrap();
        let mut p = Pixmap::new(32, 20).unwrap();
        p.fill(resvg::tiny_skia::Color::from_rgba8(
            rgb[0], rgb[1], rgb[2], 255,
        ));
        let rendered = figlens::search::visual::RenderedUnit {
            image: QueryImage::from_pixmap(&p, None).unwrap(),
            diagnostics: Vec::new(),
            diagnostics_truncated: false,
            bounds: serde_json::Map::new(),
            pixels: 0,
        };
        let key = figlens::workspace::visual::save(&conn, gen_id, rid, &rendered).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO model_vectors (profile_id, text_hash, vector) VALUES (?1, ?2, ?3)",
            rusqlite::params![profile, key.to_vec(), semantic::encode(&vector)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_refs (gen, profile_id, policy, text_hash) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![gen_id, profile, policy, key.to_vec()],
        )
        .unwrap();
    }
    for layer in [figlens::search::visual::VERSION, profile] {
        conn.execute(
            "INSERT INTO model_layers (gen, profile_id, policy, state, chunks, texts, embedded, refused, stop, job_id, updated_ms)
             VALUES (?1, ?2, ?3, 'ready', 2, 2, 2, 0, NULL, NULL, 0)",
            rusqlite::params![gen_id, layer, policy],
        )
        .unwrap();
    }
}

/// The fake child answers every image with the unit vector `bag("a")`, which is axis 1.
fn axis(i: usize) -> Vec<f32> {
    let mut v = vec![0.0; DIM];
    v[i] = 1.0;
    v
}

/// A query PNG of one flat color.
fn query_png(dir: &test_support::TestDir, rgb: [u8; 3]) -> PathBuf {
    let mut p = Pixmap::new(16, 16).unwrap();
    p.fill(resvg::tiny_skia::Color::from_rgba8(
        rgb[0], rgb[1], rgb[2], 255,
    ));
    let path = std::path::absolute(dir.join("query.png")).unwrap();
    std::fs::write(&path, p.encode_png().unwrap()).unwrap();
    path
}

/// A ready vision layer is the approximate signal: its order wins over the perceptual hash,
/// which adds only exact copies; the hash ranks alone when the model fails, and then the page
/// is partial with no continuation.
fn vision_ranks_when_ready_and_the_hash_takes_over_when_the_model_fails() {
    let dir = test_support::TestDir::new();
    let (_, fig) = indexed(&dir, false);
    let profile = configured_vision(&dir);
    // Red is nearer the query's color by hash; the vision vectors prefer the blue unit.
    visual_layers(
        &fig,
        &profile,
        [([255, 0, 0], axis(2)), ([0, 0, 255], axis(1))],
    );
    let query = query_png(&dir, [200, 40, 120]);
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_CHILD_MODE", "image") };
    let search = || {
        cli(&[
            "search",
            "--file",
            fig.to_str().unwrap(),
            "--image",
            query.to_str().unwrap(),
        ])
    };
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_CHILD_MODE", "image") };
    let reply = search();
    assert_eq!(
        reply["query"]["usedModes"],
        json!(["visual_exact", "visual_embedding"])
    );
    assert_eq!(
        reply["coverage"]["layers"]["visual"]["approximate"],
        "visual_embedding"
    );
    assert_eq!(reply["results"][0]["ref"]["nodeId"], "0:2");
    assert_eq!(
        reply["results"][0]["matches"][0],
        json!({"basis": "visual_embedding", "cosine": 1.0})
    );
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_CHILD_MODE", "image-fail") };
    let reply = search();
    assert_eq!(reply["query"]["usedModes"], json!(["visual_hash"]));
    assert_eq!(
        reply["coverage"]["layers"]["visual"]["embedding"]["reasons"][0]["code"],
        "runtime_failed"
    );
    assert_eq!(reply["results"][0]["ref"]["nodeId"], "0:1");
    assert_eq!(
        (
            reply["coverage"]["complete"].clone(),
            reply["nextCursor"].clone()
        ),
        (json!(false), serde_json::Value::Null)
    );
    unsafe { std::env::remove_var("SEMANTIC_CHILD_MODE") };
}

/// A partial layer's stored vectors cannot contribute to the workspace ranking, so its hash
/// fallback must not start a vision child just to discard the inference.
fn a_partial_vision_layer_uses_hashes_without_starting_the_model() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, false);
    let profile = configured_vision(&dir);
    visual_layers(
        &fig,
        &profile,
        [([255, 0, 0], axis(2)), ([0, 0, 255], axis(1))],
    );
    rusqlite::Connection::open(prepared["paths"]["database"].as_str().unwrap())
        .unwrap()
        .execute(
            "UPDATE model_layers SET state = 'partial' WHERE profile_id = ?1",
            [&profile],
        )
        .unwrap();
    let query = query_png(&dir, [200, 40, 120]);
    let pid = std::path::absolute(dir.join("unneeded-vision.pid")).unwrap();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe {
        std::env::set_var("SEMANTIC_CHILD_MODE", "image");
        std::env::set_var("SEMANTIC_CHILD_PID", &pid);
    }
    let reply = cli(&[
        "search",
        "--file",
        fig.to_str().unwrap(),
        "--image",
        query.to_str().unwrap(),
    ]);
    unsafe {
        std::env::remove_var("SEMANTIC_CHILD_MODE");
        std::env::remove_var("SEMANTIC_CHILD_PID");
    }
    assert_eq!(reply["query"]["usedModes"], json!(["visual_hash"]));
    assert_eq!(
        reply["coverage"]["layers"]["visual"]["embedding"]["state"],
        "partial"
    );
    assert!(
        !pid.exists(),
        "hash fallback started a vision model it cannot use"
    );
}

/// An MCP image search waiting on a hung vision child ends on `notifications/cancelled`, and
/// the child is gone.
#[cfg(target_os = "linux")]
fn mcp_cancel_stops_an_image_search_and_its_vision_child() {
    use std::io::{BufRead, BufReader, Write};
    let dir = test_support::TestDir::new();
    let (report, fig) = indexed(&dir, false);
    let profile = configured_vision(&dir);
    visual_layers(
        &fig,
        &profile,
        [([255, 0, 0], axis(2)), ([0, 0, 255], axis(1))],
    );
    let query = query_png(&dir, [200, 40, 120]);
    let pid_file = std::path::absolute(dir.join("child.pid")).unwrap();
    let mut mcp = std::process::Command::new(env!("CARGO_BIN_EXE_figlens"))
        .arg("mcp")
        .env("SEMANTIC_CHILD_MODE", "image-hang")
        .env("SEMANTIC_CHILD_PID", &pid_file)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let call = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "search",
        "arguments": {"workspaceId": report["workspaceId"], "image": query}}});
    writeln!(stdin, "{call}").unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while !pid_file.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(25));
    }
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let begun = Instant::now();
    let note =
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 9}});
    writeln!(stdin, "{note}").unwrap();
    let mut line = String::new();
    BufReader::new(mcp.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("cancelled"), "{line}");
    drop(stdin);
    assert!(mcp.wait().unwrap().success());
    assert!(
        begun.elapsed() < Duration::from_secs(3),
        "{:?}",
        begun.elapsed()
    );
    assert!(
        all_gone(&[pid.trim().to_owned()]),
        "vision child {pid} still running"
    );
}

fn stop_ends_the_child_when_stdin_closes() {
    let rt = start("ok");
    let begun = Instant::now();
    rt.stop();
    assert!(begun.elapsed() < Duration::from_secs(1));
}

#[cfg(target_os = "linux")]
fn cancel_kills_the_childs_process_group() {
    let dir = test_support::TestDir::new();
    let file = std::path::absolute(dir.join("")).unwrap().join("pid");
    let mut rt = start(&format!("grandchild={}", file.display()));
    let pid: i32 = std::fs::read_to_string(&file).unwrap().parse().unwrap();
    let got = rt.embed(Kind::Query, &texts(&["a"]), &AtomicBool::new(true));
    assert!(matches!(got, Err(Stop::Cancelled)), "{got:?}");
    // Gone, or dead (`Z`, then briefly `X`) until a reaper that is not this test collects it.
    let gone = || {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|s| matches!(s.split_whitespace().nth(2), Some("Z" | "X")))
            .unwrap_or(true)
    };
    let end = Instant::now() + Duration::from_secs(2);
    while !gone() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(gone());
}

/// A model directory holding one file, and the pinned file list that matches it.
fn model(dir: &test_support::TestDir, body: &str) -> (PathBuf, Vec<(&'static str, String)>) {
    model_in(dir, "model", body)
}

/// `model` in its own folder `name`, so two profiles keep their own pinned files.
fn model_in(
    dir: &test_support::TestDir,
    name: &str,
    body: &str,
) -> (PathBuf, Vec<(&'static str, String)>) {
    let model = std::path::absolute(dir.join("")).unwrap().join(name);
    std::fs::create_dir_all(&model).unwrap();
    std::fs::write(model.join("w"), body).unwrap();
    let digest = Sha256::digest(body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    (model, vec![("w", digest)])
}

fn probe(dir: &test_support::TestDir, body: &str) -> Profile {
    let (model, files) = model(dir, body);
    let files: Vec<(&str, &str)> = files.iter().map(|(n, d)| (*n, d.as_str())).collect();
    let exe = std::env::current_exe().unwrap();
    Profile::probe(&exe, &model, &files, &AtomicBool::new(false)).unwrap()
}

fn profile_id_changes_with_any_model_file() {
    let dir = test_support::TestDir::new();
    let a = probe(&dir, "one");
    assert_eq!((a.dim, &a.contract["model"]), (DIM, &json!("fake")));
    assert_eq!(probe(&dir, "one").id, a.id);
    assert_ne!(probe(&dir, "two").id, a.id);
}

fn configure_records_a_verified_profile_and_remove_forgets_it() {
    let dir = test_support::TestDir::new();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe {
        std::env::set_var(
            "XDG_CONFIG_HOME",
            std::path::absolute(dir.join("")).unwrap().join("config"),
        )
    };
    let storage = figlens::workspace::storage(None).unwrap();
    let (model, files) = model(&dir, "weights");
    let files: &'static [(&str, &str)] = Box::leak(
        files
            .into_iter()
            .map(|(n, d)| (n, &*Box::leak(d.into_boxed_str())))
            .collect(),
    );
    let k = profile::Known {
        name: "fake",
        model: "fake",
        revision: "0",
        license: "MIT",
        modality: "text",
        files,
    };
    let empty = profile::status(&storage).unwrap();
    assert!(empty["setup"].as_array().is_some_and(|s| !s.is_empty()));
    let shipped = profile::default_runtime().unwrap();
    assert_eq!(
        (&empty["configRoot"], &empty["defaultRuntime"]),
        (
            &json!(storage.config_root()),
            &json!({"path": shipped, "available": shipped.is_file()})
        )
    );
    assert!(
        storage
            .config_root()
            .starts_with(std::path::absolute(dir.join("")).unwrap().join("config"))
    );
    assert!(
        !storage.config_root().join("models.json").exists(),
        "status wrote the record"
    );
    let exe = std::env::current_exe().unwrap();
    let got =
        profile::configure(&storage, &k, &model, Some(&exe), &AtomicBool::new(false)).unwrap();
    let current = profile::active(&storage).unwrap().unwrap();
    assert_eq!(
        got["configured"]["profileId"].as_str(),
        Some(current.id.as_str())
    );
    assert_eq!(
        profile::status(&storage).unwrap()["profiles"][0]["state"],
        "ready"
    );
    assert_eq!(profile::remove(&storage, "fake").unwrap()["removed"], true);
    assert!(profile::active(&storage).unwrap().is_none());
    assert!(model.join("w").is_file());
}

fn configure_refuses_files_that_are_not_the_pinned_model() {
    let dir = test_support::TestDir::new();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe {
        std::env::set_var(
            "XDG_CONFIG_HOME",
            std::path::absolute(dir.join("")).unwrap().join("config"),
        )
    };
    let storage = figlens::workspace::storage(None).unwrap();
    let (model, _) = model(&dir, "not the model");
    let exe = std::env::current_exe().unwrap();
    let k = profile::known("bge-m3").unwrap();
    let err =
        profile::configure(&storage, k, &model, Some(&exe), &AtomicBool::new(false)).unwrap_err();
    let kind = err
        .downcast_ref::<figlens::FigError>()
        .map(figlens::FigError::kind);
    assert_eq!(kind, Some(figlens::ErrorKind::InvalidArguments));
    assert!(storage.models().unwrap().is_none());
}

fn warm_runtime_is_reused_across_requests() {
    let dir = test_support::TestDir::new();
    let p = probe(&dir, "weights");
    let no = AtomicBool::new(false);
    let pid = |rt: &mut Runtime| Ok(rt.pid());
    let first = profile::with_runtime(&p, &no, pid).unwrap();
    assert_eq!(profile::with_runtime(&p, &no, pid).unwrap(), first);
}

/// A hybrid search alternates text and image requests: each modality keeps its own warm child,
/// and cancelling an image request kills only the image child.
fn text_and_image_children_stay_warm_side_by_side() {
    let dir = test_support::TestDir::new();
    let storage = configured(&dir);
    configured_vision(&dir);
    let text = profile::active(&storage).unwrap().unwrap();
    let image = profile::active_visual(&storage).unwrap().unwrap();
    let no = AtomicBool::new(false);
    let pid = |rt: &mut Runtime| Ok(rt.pid());
    // The fake child reads its mode when it starts; each start below sets the one it needs.
    let started = |mode: Option<&str>, p: &Profile| {
        // SAFETY: this harness runs one test at a time on the main thread.
        unsafe {
            match mode {
                Some(m) => std::env::set_var("SEMANTIC_CHILD_MODE", m),
                None => std::env::remove_var("SEMANTIC_CHILD_MODE"),
            }
        }
        profile::with_runtime(p, &no, pid).unwrap()
    };
    let t = started(None, &text);
    // The image child answers its contract, then hangs on any batch, so a cancel must end it.
    let i = started(Some("image-hang"), &image);
    assert_ne!(t, i);
    for _ in 0..2 {
        assert_eq!(
            started(Some("hang"), &text),
            t,
            "the text child was restarted"
        );
        assert_eq!(
            started(Some("hang"), &image),
            i,
            "the image child was restarted"
        );
    }
    // An image request cancelled mid-batch ends the image child; the text child serves on.
    let cancel = AtomicBool::new(false);
    let images = [QueryImage::from_pixmap(&Pixmap::new(8, 8).unwrap(), None).unwrap()];
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let stopped =
            profile::with_runtime(&image, &cancel, |rt| rt.embed_images(&images, &cancel));
        assert!(matches!(stopped, Err(Stop::Cancelled)), "{stopped:?}");
    });
    assert_eq!(
        started(Some("hang"), &text),
        t,
        "cancelling an image request touched the text child"
    );
    assert_ne!(
        started(Some("image"), &image),
        i,
        "the cancelled image child was reused"
    );
    unsafe { std::env::remove_var("SEMANTIC_CHILD_MODE") };
}

/// Configures a fake profile in a fresh config root and returns the storage.
fn configured(dir: &test_support::TestDir) -> figlens::workspace::Storage {
    configured_with(dir, "weights")
}

/// `configured` with model file contents `body`: another body is another profile.
fn configured_with(dir: &test_support::TestDir, body: &str) -> figlens::workspace::Storage {
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe {
        std::env::set_var(
            "XDG_CONFIG_HOME",
            std::path::absolute(dir.join("")).unwrap().join("config"),
        )
    };
    let storage = figlens::workspace::storage(None).unwrap();
    let (model, files) = model(dir, body);
    let files: &'static [(&str, &str)] = Box::leak(
        files
            .into_iter()
            .map(|(n, d)| (n, &*Box::leak(d.into_boxed_str())))
            .collect(),
    );
    let k = profile::Known {
        name: "fake",
        model: "fake",
        revision: "0",
        license: "MIT",
        modality: "text",
        files,
    };
    let exe = std::env::current_exe().unwrap();
    profile::configure(&storage, &k, &model, Some(&exe), &AtomicBool::new(false)).unwrap();
    storage
}

fn request(query: &str, limit: usize, cursor: Option<String>) -> figlens::search::Request {
    figlens::search::Request {
        query: query.into(),
        scope: "0:0".into(),
        types: Vec::new(),
        include_hidden: false,
        include_internal: false,
        limit,
        cursor,
    }
}

const FIG: &str = "examples/first-success/design.fig";

fn semantic_search_pages_by_meaning_without_text_spans() {
    let dir = test_support::TestDir::new();
    let storage = configured(&dir);
    let no = AtomicBool::new(false);
    let search = |req| {
        figlens::search::semantic::search(Path::new(FIG), &req, Mode::Semantic, &storage, &no)
            .unwrap()
    };
    let first = search(request("task", 1, None));
    assert_eq!(first["query"]["usedModes"], json!(["semantic"]));
    assert_eq!(first["coverage"]["layers"]["semantic"]["state"], "ready");
    let m = &first["results"][0]["matches"][0];
    assert_eq!(
        (m["basis"].as_str(), m.get("spans"), m.get("snippet")),
        (Some("semantic"), None, None)
    );
    let next = search(request(
        "task",
        1,
        first["nextCursor"].as_str().map(str::to_owned),
    ));
    assert_eq!(next["results"][0]["rank"], 2);
    assert_ne!(next["results"][0]["ref"], first["results"][0]["ref"]);
}

fn without_a_profile_hybrid_says_why_and_semantic_refuses() {
    let dir = test_support::TestDir::new();
    let storage = configured(&dir);
    profile::remove(&storage, "fake").unwrap();
    let no = AtomicBool::new(false);
    let path = Path::new(FIG);
    let hybrid = figlens::search::semantic::search(
        path,
        &request("task", 5, None),
        Mode::Hybrid,
        &storage,
        &no,
    )
    .unwrap();
    assert_eq!(hybrid["query"]["usedModes"], json!(["text"]));
    assert_eq!(
        hybrid["coverage"]["layers"]["semantic"]["reasons"][0]["code"],
        "no_profile"
    );
    let err = figlens::search::semantic::search(
        path,
        &request("task", 5, None),
        Mode::Semantic,
        &storage,
        &no,
    )
    .unwrap_err();
    let kind = err
        .downcast_ref::<figlens::FigError>()
        .map(figlens::FigError::kind);
    assert_eq!(kind, Some(figlens::ErrorKind::ModeUnavailable));
}

fn mcp_hybrid_without_a_profile_reuses_the_text_index() {
    use std::io::{BufRead, BufReader, Write};
    let dir = test_support::TestDir::new();
    let root = std::path::absolute(dir.join("")).unwrap();
    let mut mcp = figlens(&["mcp"]);
    for var in [
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
    ] {
        mcp.env(var, root.join(var));
    }
    let mut mcp = mcp
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let mut stdout = BufReader::new(mcp.stdout.take().unwrap()).lines();
    // Each call waits for its reply, so hybrid starts after text search's build; end of input
    // would also cancel a model-mode call still running.
    let [text, hybrid] = ["text", "hybrid"].map(|mode| {
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "search",
            "arguments": {"file": std::path::absolute(FIG).unwrap(), "query": "card", "mode": mode}}});
        writeln!(stdin, "{call}").unwrap();
        let reply: serde_json::Value =
            serde_json::from_str(&stdout.next().unwrap().unwrap()).unwrap();
        reply["result"]["structuredContent"].clone()
    });
    drop(stdin);
    assert!(mcp.wait().unwrap().success());
    assert_eq!(
        hybrid["coverage"]["layers"]["semantic"]["reasons"][0]["code"],
        "no_profile"
    );
    assert_eq!(hybrid["source"]["freshness"]["reusedIndex"], true);
    let refs = |v: &serde_json::Value| -> Vec<serde_json::Value> {
        v["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["ref"].clone())
            .collect()
    };
    assert!(!refs(&text).is_empty());
    assert_eq!(refs(&hybrid), refs(&text));
}

fn a_changed_model_file_is_refused_before_the_child_starts() {
    let dir = test_support::TestDir::new();
    let p = probe(&dir, "weights to change");
    std::fs::write(
        std::path::absolute(dir.join(""))
            .unwrap()
            .join("model")
            .join("w"),
        "other weights",
    )
    .unwrap();
    let got = profile::with_runtime(&p, &AtomicBool::new(false), |rt| Ok(rt.pid()));
    assert!(
        matches!(&got, Err(Stop::Failed(m)) if m.contains("changed since models configure")),
        "{got:?}"
    );
}

#[cfg(unix)]
fn a_fifo_model_file_is_refused_without_blocking() {
    let dir = test_support::TestDir::new();
    let model = dir.join("model");
    std::fs::create_dir_all(&model).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(model.join("w"))
        .status()
        .unwrap();
    assert!(made.success());
    let exe = std::env::current_exe().unwrap();
    let digest = "0".repeat(64);
    let begun = Instant::now();
    let got = Profile::probe(&exe, &model, &[("w", &digest)], &AtomicBool::new(false));
    assert!(got.is_err_and(|e| e.to_string().contains("not a regular file")));
    assert!(begun.elapsed() < Duration::from_secs(2));
}

/// `figlens mcp` with a profile whose child hangs embedding, one semantic search in flight,
/// then `stop` (a cancel notification, or the end of input) and the reply that comes back.
#[cfg(target_os = "linux")]
fn mcp_semantic_search_stopped_by(cancel: bool) {
    use std::io::{BufRead, BufReader, Write};
    let dir = test_support::TestDir::new();
    configured(&dir);
    let pid_file = std::path::absolute(dir.join("child.pid")).unwrap();
    let mut mcp = std::process::Command::new(env!("CARGO_BIN_EXE_figlens"))
        .arg("mcp")
        .env("SEMANTIC_CHILD_MODE", "hang")
        .env("SEMANTIC_CHILD_PID", &pid_file)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let call = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "search",
        "arguments": {"file": std::path::absolute(FIG).unwrap(), "query": "task", "mode": "semantic"}}});
    writeln!(stdin, "{call}").unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while !pid_file.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(25));
    }
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let begun = Instant::now();
    if cancel {
        let note = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}});
        writeln!(stdin, "{note}").unwrap();
        let mut line = String::new();
        BufReader::new(mcp.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.contains("cancelled"), "{line}");
        drop(stdin);
    } else {
        drop(stdin);
    }
    let status = mcp.wait().unwrap();
    assert!(status.success() || !cancel, "{status:?}");
    assert!(
        begun.elapsed() < Duration::from_secs(3),
        "{:?}",
        begun.elapsed()
    );
    let gone = || {
        std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
            .map(|s| matches!(s.split_whitespace().nth(2), Some("Z" | "X")))
            .unwrap_or(true)
    };
    assert!(gone(), "model child {pid} still running");
}

/// `figlens mcp` with a profile whose child hangs embedding and writes its pid to `pids/`.
#[cfg(target_os = "linux")]
fn hanging_mcp(dir: &test_support::TestDir) -> (std::process::Child, PathBuf) {
    configured(dir);
    let pids = std::path::absolute(dir.join("pids")).unwrap();
    std::fs::create_dir_all(&pids).unwrap();
    let mcp = std::process::Command::new(env!("CARGO_BIN_EXE_figlens"))
        .arg("mcp")
        .env("SEMANTIC_CHILD_MODE", "hang")
        .env("SEMANTIC_CHILD_PIDS", &pids)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    (mcp, pids)
}

#[cfg(target_os = "linux")]
fn semantic_call(id: u64) -> serde_json::Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "search",
        "arguments": {"file": std::path::absolute(FIG).unwrap(), "query": "task", "mode": "semantic"}}})
}

/// Waits until `n` model children have written their pids, then returns them.
#[cfg(target_os = "linux")]
fn children(pids: &Path, n: usize) -> Vec<String> {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let found: Vec<String> = std::fs::read_dir(pids)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        if found.len() >= n || Instant::now() > end {
            return found;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(target_os = "linux")]
fn all_gone(pids: &[String]) -> bool {
    pids.iter().all(|pid| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|s| matches!(s.split_whitespace().nth(2), Some("Z" | "X")))
            .unwrap_or(true)
    })
}

#[cfg(target_os = "linux")]
fn mcp_cancel_reaches_a_running_call_after_another_lane_answers_its_id() {
    use std::io::{BufRead, BufReader, Write};
    let dir = test_support::TestDir::new();
    let (mut mcp, pids) = hanging_mcp(&dir);
    let mut stdin = mcp.stdin.take().unwrap();
    let mut out = BufReader::new(mcp.stdout.take().unwrap());
    writeln!(stdin, "{}", semantic_call(1)).unwrap();
    let running = children(&pids, 1);
    // A control-lane call reusing id 1 is answered while the search still runs.
    let jobs = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "jobs",
        "arguments": {"action": "status", "jobId": "job_none"}}});
    writeln!(stdin, "{jobs}").unwrap();
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert!(
        line.contains("job_none") || line.contains("isError"),
        "{line}"
    );
    let note =
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}});
    writeln!(stdin, "{note}").unwrap();
    line.clear();
    let begun = Instant::now();
    out.read_line(&mut line).unwrap();
    assert!(line.contains("cancelled"), "{line}");
    assert!(begun.elapsed() < Duration::from_secs(3));
    drop(stdin);
    mcp.wait().unwrap();
    assert!(all_gone(&running));
}

#[cfg(target_os = "linux")]
fn mcp_end_of_input_ends_queued_model_calls_too() {
    use std::io::Write;
    let dir = test_support::TestDir::new();
    let (mut mcp, pids) = hanging_mcp(&dir);
    let mut stdin = mcp.stdin.take().unwrap();
    writeln!(stdin, "{}", semantic_call(1)).unwrap();
    writeln!(stdin, "{}", semantic_call(2)).unwrap();
    children(&pids, 1);
    let begun = Instant::now();
    drop(stdin);
    mcp.wait().unwrap();
    assert!(
        begun.elapsed() < Duration::from_secs(5),
        "{:?}",
        begun.elapsed()
    );
    let started = children(&pids, 0);
    assert_eq!(
        started.len(),
        1,
        "the queued call started a model child after shutdown"
    );
    assert!(all_gone(&started));
}

#[cfg(target_os = "linux")]
fn mcp_cancel_stops_an_in_flight_semantic_search_and_its_child() {
    mcp_semantic_search_stopped_by(true);
}

#[cfg(target_os = "linux")]
fn mcp_end_of_input_stops_an_in_flight_semantic_search_and_its_child() {
    mcp_semantic_search_stopped_by(false);
}

/// A workspace test home: every XDG root inside `dir`, a fake profile configured (unless
/// `profile` is false) and `FIG` prepared with scope `0:0` by the CLI. Returns the prepare
/// report and the copied file.
fn indexed(dir: &test_support::TestDir, profile: bool) -> (serde_json::Value, PathBuf) {
    indexed_from(dir, profile, Path::new(FIG))
}

/// `indexed` of the design at `source`, copied first.
fn indexed_from(
    dir: &test_support::TestDir,
    profile: bool,
    source: &Path,
) -> (serde_json::Value, PathBuf) {
    let root = std::path::absolute(dir.join("")).unwrap();
    for (var, sub) in [
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CONFIG_HOME", "config"),
    ] {
        // SAFETY: this harness runs one test at a time on the main thread.
        unsafe { std::env::set_var(var, root.join(sub)) };
    }
    if profile {
        configured(dir);
    }
    let fig = root.join("design.fig");
    std::fs::copy(source, &fig).unwrap();
    let report = cli(&["index", "prepare", fig.to_str().unwrap(), "--scope", "0:0"]);
    (report, fig)
}

fn figlens(args: &[&str]) -> std::process::Command {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_figlens"));
    cmd.args(args).env_remove("FIGLENS_TEST_HOLD");
    cmd
}

/// A successful CLI call's JSON report.
fn cli(args: &[&str]) -> serde_json::Value {
    let out = figlens(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn workspace_semantic_search_says_the_layer_is_pending_and_names_the_embed_step() {
    let dir = test_support::TestDir::new();
    let (_, fig) = indexed(&dir, true);
    let fig = fig.to_str().unwrap();
    let semantic = cli(&["search", "--file", fig, "task", "--mode", "semantic"]);
    let layer = &semantic["coverage"]["layers"]["semantic"];
    assert_eq!(
        (layer["state"].as_str(), semantic["nextCursor"].is_null()),
        (Some("pending"), true)
    );
    let steps = semantic["nextSteps"].to_string();
    assert!(steps.contains("\"embed\""), "{steps}");
    // "card" is also a layer name, so the text channel answers while the layer is pending.
    let hybrid = cli(&["search", "--file", fig, "card", "--mode", "hybrid"]);
    // No vector exists yet, so only the text channel answered.
    assert_eq!(hybrid["query"]["usedModes"], json!(["text"]));
    assert!(hybrid["results"].as_array().is_some_and(|r| !r.is_empty()));
    assert_eq!(hybrid["coverage"]["complete"], false);
}

fn db(prepared: &serde_json::Value) -> rusqlite::Connection {
    let path = prepared["paths"]["database"].as_str().unwrap();
    rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn count(conn: &rusqlite::Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// `index embed` of scope `0:0` started in the background, held once its layer reads
/// `building`; returns the CLI process and the hold file to remove.
fn held_embed(dir: &test_support::TestDir, ws: &str) -> (std::process::Child, PathBuf) {
    let hold = std::path::absolute(dir.join("hold")).unwrap();
    std::fs::write(&hold, "").unwrap();
    let child = figlens(&["index", "embed", "--id", ws, "--scope", "0:0"])
        .env("FIGLENS_TEST_HOLD", format!("embed:{}", hold.display()))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let reached = hold.with_extension("reached");
    let end = Instant::now() + Duration::from_secs(60);
    while !reached.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(reached.exists(), "the embed worker never reached its hold");
    (child, hold)
}

fn a_transient_model_error_fails_the_embed_without_refusing_texts() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_EMBED_FAIL", "1") };
    let out = figlens(&["index", "embed", "--id", ws, "--scope", "0:0"])
        .output()
        .unwrap();
    unsafe { std::env::remove_var("SEMANTIC_EMBED_FAIL") };
    assert!(String::from_utf8_lossy(&out.stdout).contains("failed") || !out.status.success());
    let conn = db(&prepared);
    assert_eq!(count(&conn, "SELECT count(*) FROM model_vectors"), 0);
    let again = cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    assert_eq!(again["jobs"][0]["state"], "succeeded");
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM model_layers WHERE state = 'ready' AND refused = 0"
        ),
        1
    );
}

fn workspace_semantic_search_pages_a_built_layer() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    let fig = fig.to_str().unwrap();
    let ask = |cursor: Option<&str>| {
        let mut args = vec![
            "search", "--file", fig, "task", "--mode", "semantic", "--limit", "1",
        ];
        args.extend(cursor.map(|c| ["--cursor", c]).into_iter().flatten());
        cli(&args)
    };
    let first = ask(None);
    assert_eq!(first["coverage"]["layers"]["semantic"]["state"], "ready");
    assert_eq!(first["results"][0]["matches"][0]["basis"], "semantic");
    let next = ask(first["nextCursor"].as_str());
    assert_eq!(next["results"][0]["rank"], 2);
    assert_ne!(next["results"][0]["ref"], first["results"][0]["ref"]);
}

fn embed_job_publishes_a_layer_and_later_ones_reuse_its_vectors() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let log = std::path::absolute(dir.join("embed.log")).unwrap();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_EMBED_LOG", &log) };
    let first = cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    let job = &first["jobs"][0];
    assert_eq!(
        (job["kind"].as_str(), job["state"].as_str()),
        (Some("embed"), Some("succeeded"))
    );
    let conn = db(&prepared);
    let texts = count(
        &conn,
        "SELECT texts FROM model_layers WHERE state = 'ready'",
    );
    assert!(texts > 0);
    assert_eq!(
        [
            count(&conn, "SELECT embedded FROM model_layers"),
            count(&conn, "SELECT count(*) FROM model_refs"),
            count(&conn, "SELECT count(*) FROM model_vectors"),
        ],
        [texts; 3]
    );
    let loaded = std::fs::read_to_string(&log).unwrap();
    // A rebuild publishes a new generation of the same texts: its layer references the stored
    // vectors and never loads the model.
    cli(&["index", "rebuild", "--id", ws]);
    let second = cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    assert_eq!(second["jobs"][0]["state"], "succeeded");
    assert_ne!(second["jobs"][0]["generation"], job["generation"]);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), loaded);
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM model_layers WHERE state = 'ready'"
        ),
        2
    );
    // The next rebuild drops the first generation; the second still references every vector.
    cli(&["index", "rebuild", "--id", ws]);
    assert_eq!(count(&conn, "SELECT count(*) FROM model_vectors"), texts);
    // The one after drops the second; no generation references a vector any more.
    cli(&["index", "rebuild", "--id", ws]);
    assert_eq!(count(&conn, "SELECT count(*) FROM model_vectors"), 0);
    // SAFETY: as above.
    unsafe { std::env::remove_var("SEMANTIC_EMBED_LOG") };
}

fn a_cancelled_configure_reports_cancelled_and_records_nothing() {
    let dir = test_support::TestDir::new();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe {
        std::env::set_var(
            "XDG_CONFIG_HOME",
            std::path::absolute(dir.join("config")).unwrap(),
        )
    };
    let storage = figlens::workspace::storage(None).unwrap();
    let (model, files) = model(&dir, "weights");
    let files: &'static [(&str, &str)] = Box::leak(
        files
            .into_iter()
            .map(|(n, d)| (n, &*Box::leak(d.into_boxed_str())))
            .collect(),
    );
    let k = profile::Known {
        name: "fake",
        modality: "text",
        model: "fake",
        revision: "0",
        license: "MIT",
        files,
    };
    let exe = std::env::current_exe().unwrap();
    let err =
        profile::configure(&storage, &k, &model, Some(&exe), &AtomicBool::new(true)).unwrap_err();
    let kind = err
        .downcast_ref::<figlens::FigError>()
        .map(figlens::FigError::kind);
    assert_eq!(kind, Some(figlens::ErrorKind::Cancelled));
    assert!(storage.models().unwrap().is_none());
}

fn index_track_does_not_wait_for_a_running_embed() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let (mut owner, hold) = held_embed(&dir, ws);
    let tracked = figlens(&[
        "index",
        "track",
        "--file",
        fig.to_str().unwrap(),
        "--scope",
        "0:0",
    ])
    .output()
    .unwrap();
    std::fs::remove_file(&hold).unwrap();
    owner.wait().unwrap();
    assert!(
        tracked.status.success(),
        "{}",
        String::from_utf8_lossy(&tracked.stderr)
    );
}

fn cancel_of_a_running_embed_kills_its_worker_and_marks_the_layer_failed() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let pids = std::path::absolute(dir.join("pids")).unwrap();
    std::fs::create_dir_all(&pids).unwrap();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_CHILD_PIDS", &pids) };
    let (mut owner, hold) = held_embed(&dir, ws);
    unsafe { std::env::remove_var("SEMANTIC_CHILD_PIDS") };
    let conn = db(&prepared);
    let job: String = conn
        .query_row("SELECT job_id FROM jobs WHERE kind = 'embed'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let cancelled = cli(&["jobs", "cancel", &job]);
    assert_eq!(
        (cancelled["cancel"].as_str(), cancelled["state"].as_str()),
        (Some("accepted"), Some("cancelled"))
    );
    #[cfg(target_os = "linux")]
    assert!(all_gone(&children(&pids, 1)));
    // Released after the cancel: a worker still running would now write its layer.
    std::fs::remove_file(&hold).unwrap();
    assert!(!owner.wait().unwrap().success());
    std::thread::sleep(Duration::from_millis(300));
    // The cancel recorded the layers it left building as failed, never as ongoing work.
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) > 0 AND count(*) = sum(state = 'failed') FROM model_layers"
        ),
        1
    );
}

fn a_newer_publication_fences_out_a_running_embed() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let (owner, hold) = held_embed(&dir, ws);
    // The text build runs and publishes while the model job still holds its layer.
    let rebuilt = cli(&["index", "rebuild", "--id", ws]);
    assert_eq!(rebuilt["jobs"][0]["state"], "succeeded");
    std::fs::remove_file(&hold).unwrap();
    let out = owner.wait_with_output().unwrap();
    assert!(!out.status.success());
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let job = &report["jobs"][0];
    assert_eq!(job["state"], "failed");
    assert!(
        job["error"]["message"]
            .as_str()
            .unwrap()
            .contains("superseded")
    );
    let conn = db(&prepared);
    // The fenced-out job's terminal write marks any layer it left building failed.
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM model_layers WHERE state <> 'failed'"
        ),
        0
    );
}

fn an_mcp_text_build_queues_and_runs_its_embed_on_the_model_lane() {
    use std::io::Write;
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, true);
    let mut mcp = figlens(&["mcp"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "index",
        "arguments": {"action": "refresh", "workspaceId": prepared["workspaceId"]}}});
    let mut stdin = mcp.stdin.take().unwrap();
    writeln!(stdin, "{call}").unwrap();
    let conn = db(&prepared);
    let ready = || {
        count(
            &conn,
            "SELECT count(*) FROM model_layers WHERE state = 'ready'",
        )
    };
    let end = Instant::now() + Duration::from_secs(60);
    while ready() == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(stdin);
    mcp.wait().unwrap();
    assert_eq!(ready(), 1);
}

const VISUAL_POLICY: &str = figlens::workspace::visual::POLICY;

/// `index visual` of scope `0:0` started in the background, held at `stage`; returns the CLI
/// process and the hold file to remove.
fn held_visual(
    dir: &test_support::TestDir,
    ws: &str,
    stage: &str,
) -> (std::process::Child, PathBuf) {
    let hold = std::path::absolute(dir.join("hold")).unwrap();
    std::fs::write(&hold, "").unwrap();
    let child = figlens(&["index", "visual", "--id", ws, "--scope", "0:0"])
        .env("FIGLENS_TEST_HOLD", format!("{stage}:{}", hold.display()))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let reached = hold.with_extension("reached");
    let end = Instant::now() + Duration::from_secs(60);
    while !reached.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(reached.exists(), "the visual worker never reached {stage}");
    (child, hold)
}

fn a_hash_only_visual_job_publishes_a_ready_hash_layer() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let done = cli(&["index", "visual", "--id", ws, "--scope", "0:0"]);
    let job = &done["jobs"][0];
    assert_eq!(
        (job["kind"].as_str(), job["state"].as_str()),
        (Some("visual"), Some("succeeded"))
    );
    let conn = db(&prepared);
    let units = count(
        &conn,
        "SELECT count(*) FROM visual_units WHERE raster_key IS NOT NULL",
    );
    assert!(units > 0);
    let layer: (String, i64, i64) = conn
        .query_row(
            "SELECT state, chunks, embedded FROM model_layers WHERE profile_id = 'visual-hash-1' AND policy = ?1",
            [VISUAL_POLICY],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(layer, ("ready".to_owned(), units, units));
    assert!(count(&conn, "SELECT count(*) FROM visual_rasters") > 0);
}

fn a_vision_visual_job_writes_refs_and_vectors_and_reuses_them_after_a_rebuild() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    configured_vision(&dir);
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::remove_var("SEMANTIC_CHILD_MODE") };
    let ws = prepared["workspaceId"].as_str().unwrap();
    let log = std::path::absolute(dir.join("visual.log")).unwrap();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_EMBED_LOG", &log) };
    let first = cli(&["index", "visual", "--id", ws, "--scope", "0:0"]);
    assert_eq!(first["jobs"][0]["state"], "succeeded");
    let conn = db(&prepared);
    let rasters = count(
        &conn,
        "SELECT count(DISTINCT raster_key) FROM visual_units WHERE raster_key IS NOT NULL",
    );
    assert!(rasters > 0);
    let refs = format!("SELECT count(*) FROM model_refs WHERE policy = '{VISUAL_POLICY}'");
    assert_eq!(
        [
            count(&conn, &refs),
            count(&conn, "SELECT count(*) FROM model_vectors"),
            count(
                &conn,
                &format!(
                    "SELECT count(*) FROM model_layers WHERE policy = '{VISUAL_POLICY}' AND state = 'ready'"
                )
            ),
        ],
        [rasters, rasters, 2]
    );
    let loaded = std::fs::read_to_string(&log).unwrap();
    assert!(loaded.starts_with("load"), "{loaded}");
    // A rebuild publishes a new generation of the same pixels: its layer references the
    // stored vectors and never loads the model.
    let rebuilt = cli(&["index", "rebuild", "--id", ws]);
    let steps = rebuilt["jobs"][0]["nextSteps"].to_string();
    assert!(steps.contains("\"visual\""), "{steps}");
    let second = cli(&["index", "visual", "--id", ws, "--scope", "0:0"]);
    assert_eq!(second["jobs"][0]["state"], "succeeded");
    assert_ne!(
        second["jobs"][0]["generation"],
        first["jobs"][0]["generation"]
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), loaded);
    assert_eq!(count(&conn, &refs), 2 * rasters);
    // SAFETY: as above.
    unsafe { std::env::remove_var("SEMANTIC_EMBED_LOG") };
}

fn cancel_of_a_running_visual_job_kills_its_worker_and_marks_the_layer_failed() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    configured_vision(&dir);
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::remove_var("SEMANTIC_CHILD_MODE") };
    let ws = prepared["workspaceId"].as_str().unwrap();
    let pids = std::path::absolute(dir.join("pids")).unwrap();
    std::fs::create_dir_all(&pids).unwrap();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_CHILD_PIDS", &pids) };
    let (mut owner, hold) = held_visual(&dir, ws, "embed");
    unsafe { std::env::remove_var("SEMANTIC_CHILD_PIDS") };
    let conn = db(&prepared);
    let job: String = conn
        .query_row("SELECT job_id FROM jobs WHERE kind = 'visual'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let cancelled = cli(&["jobs", "cancel", &job]);
    assert_eq!(
        (cancelled["cancel"].as_str(), cancelled["state"].as_str()),
        (Some("accepted"), Some("cancelled"))
    );
    #[cfg(target_os = "linux")]
    assert!(all_gone(&children(&pids, 1)));
    // Released after the cancel: a worker still running would now write its layers.
    std::fs::remove_file(&hold).unwrap();
    assert!(!owner.wait().unwrap().success());
    std::thread::sleep(Duration::from_millis(300));
    // The hash layer published when rendering ended stays ready; the cancelled vision layer
    // reads failed, never as ongoing work.
    assert_eq!(layers(&conn), "failed,ready");
}

/// Each visual layer's state, the vision one first.
fn layers(conn: &rusqlite::Connection) -> String {
    conn.query_row(
        "SELECT group_concat(state, ',') FROM (SELECT state FROM model_layers
         WHERE policy = ?1 ORDER BY profile_id = 'visual-hash-1')",
        [VISUAL_POLICY],
        |r| r.get(0),
    )
    .unwrap()
}

/// The last job of a CLI report's `jobs`.
fn steps(report: &serde_json::Value) -> String {
    report["jobs"][0]["nextSteps"].to_string()
}

fn a_vision_failure_keeps_an_already_ready_hash_layer_ready() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    let ws = prepared["workspaceId"].as_str().unwrap();
    cli(&["index", "visual", "--id", ws, "--scope", "0:0"]);
    configured_vision(&dir);
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::remove_var("SEMANTIC_CHILD_MODE") };
    unsafe { std::env::set_var("SEMANTIC_EMBED_FAIL", "1") };
    let out = figlens(&["index", "visual", "--id", ws, "--scope", "0:0"])
        .output()
        .unwrap();
    unsafe { std::env::remove_var("SEMANTIC_EMBED_FAIL") };
    assert!(!out.status.success());
    assert_eq!(layers(&db(&prepared)), "failed,ready");
}

fn a_dead_owners_cancelled_visual_job_marks_its_layer_failed() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    configured_vision(&dir);
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::remove_var("SEMANTIC_CHILD_MODE") };
    let ws = prepared["workspaceId"].as_str().unwrap();
    let (mut owner, hold) = held_visual(&dir, ws, "embed");
    owner.kill().unwrap();
    owner.wait().unwrap();
    let conn = db(&prepared);
    let job: String = conn
        .query_row("SELECT job_id FROM jobs WHERE kind = 'visual'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let cancelled = cli(&["jobs", "cancel", &job]);
    std::fs::remove_file(&hold).unwrap();
    assert_eq!(
        (cancelled["state"].as_str(), layers(&conn).as_str()),
        (Some("cancelled"), "failed,ready")
    );
}

fn a_scope_keeps_its_visual_step_across_two_rebuilds() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    let ws = prepared["workspaceId"].as_str().unwrap();
    cli(&["index", "visual", "--id", ws, "--scope", "0:0"]);
    let first = cli(&["index", "rebuild", "--id", ws]);
    // A model lane submits the new generation's job; another save lands before it runs.
    let storage = figlens::workspace::storage(None).unwrap();
    figlens::workspace::jobs::visual_after(&storage, &first["jobs"][0]).unwrap();
    // The generation that had the layer is gone; the queued job keeps the scope wanting one.
    let second = cli(&["index", "rebuild", "--id", ws]);
    assert!(steps(&second).contains("\"visual\""), "{}", steps(&second));
}

fn an_index_too_large_to_search_is_offered_no_model_layer() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    cli(&["index", "visual", "--id", ws, "--scope", "0:0"]);
    let rebuild = ["index", "rebuild", "--id", ws];
    let offered = cli(&rebuild);
    for layer in ["\"embed\"", "\"visual\""] {
        assert!(steps(&offered).contains(layer), "{}", steps(&offered));
    }
    // A finished layer's search names its source: another one may be too large to search.
    for (action, input) in [("embed", "mode"), ("visual", "image")] {
        let built = cli(&["index", action, "--id", ws, "--scope", "0:0"]);
        let search = &built["jobs"][0]["nextSteps"][0]["arguments"];
        assert!(search[input].is_string(), "{built}");
        assert_eq!(search["sourceId"], prepared["source"]["sourceId"]);
    }
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("FIGLENS_TEST_QUERY_RECORDS", "1") };
    let large = cli(&rebuild);
    // An embed asked for anyway is refused, and its job does not offer the same embed again.
    let embed = figlens(&["index", "embed", "--id", ws, "--scope", "0:0"])
        .output()
        .unwrap();
    unsafe { std::env::remove_var("FIGLENS_TEST_QUERY_RECORDS") };
    let refused: serde_json::Value = serde_json::from_slice(&embed.stdout).unwrap();
    assert_eq!(
        refused["jobs"][0]["error"]["code"], "query_work_limit",
        "{refused}"
    );
    // A visual job of it that failed is not offered again either.
    let visual: String = db(&prepared)
        .query_row(
            "SELECT job_id FROM jobs WHERE kind = 'visual' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    rusqlite::Connection::open(prepared["paths"]["database"].as_str().unwrap())
        .unwrap()
        .execute(
            "UPDATE jobs SET state = 'failed' WHERE job_id = ?1",
            [&visual],
        )
        .unwrap();
    // SAFETY: as above.
    unsafe { std::env::set_var("FIGLENS_TEST_QUERY_RECORDS", "1") };
    let visual = json!({"jobs": [cli(&["jobs", "status", &visual])]});
    unsafe { std::env::remove_var("FIGLENS_TEST_QUERY_RECORDS") };
    for report in [&large, &refused, &visual] {
        let steps = report["jobs"][0]["nextSteps"].as_array().unwrap();
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert_eq!(steps[0]["requires"], "node_choice", "{steps:?}");
    }
}

fn a_partial_visual_layer_is_not_queued_again() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, false);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let out = figlens(&["index", "visual", "--id", ws, "--scope", "0:0"])
        .env("FIGLENS_TEST_RENDER_FAIL", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    let refreshed = cli(&[
        "index",
        "refresh",
        "--file",
        fig.to_str().unwrap(),
        "--scope",
        "0:0",
    ]);
    assert!(
        !steps(&refreshed).contains("\"visual\""),
        "{}",
        steps(&refreshed)
    );
}

fn a_vision_profile_configured_later_names_the_visual_step() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, false);
    let ws = prepared["workspaceId"].as_str().unwrap();
    cli(&["index", "visual", "--id", ws, "--scope", "0:0"]);
    configured_vision(&dir);
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::remove_var("SEMANTIC_CHILD_MODE") };
    let refreshed = cli(&[
        "index",
        "refresh",
        "--file",
        fig.to_str().unwrap(),
        "--scope",
        "0:0",
    ]);
    assert!(
        steps(&refreshed).contains("\"visual\""),
        "{}",
        steps(&refreshed)
    );
}

fn visual_after_submits_and_runs_the_republished_scopes_job() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    let ws = prepared["workspaceId"].as_str().unwrap();
    cli(&["index", "visual", "--id", ws, "--scope", "0:0"]);
    let rebuilt = cli(&["index", "rebuild", "--id", ws]);
    let storage = figlens::workspace::storage(None).unwrap();
    // The owner a model lane is: it submits the job, then runs it.
    let job = figlens::workspace::jobs::visual_after(&storage, &rebuilt["jobs"][0]).unwrap();
    let done =
        figlens::workspace::jobs::run(&storage, ws, &job, &AtomicBool::new(false), &mut |_| {})
            .unwrap();
    assert_eq!(
        (done["state"].as_str(), &done["generation"]),
        (Some("succeeded"), &rebuilt["jobs"][0]["generation"])
    );
}

fn a_newer_publication_fences_out_a_running_visual_job() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let (owner, hold) = held_visual(&dir, ws, "render");
    // The text build runs and publishes while the visual job holds its render.
    let rebuilt = cli(&["index", "rebuild", "--id", ws]);
    assert_eq!(rebuilt["jobs"][0]["state"], "succeeded");
    std::fs::remove_file(&hold).unwrap();
    let out = owner.wait_with_output().unwrap();
    assert!(!out.status.success());
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let job = &report["jobs"][0];
    assert_eq!(job["state"], "failed");
    assert!(
        job["error"]["message"]
            .as_str()
            .unwrap()
            .contains("superseded")
    );
    let conn = db(&prepared);
    // The fenced-out job's terminal write marks any layer it left building failed.
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM model_layers WHERE state <> 'failed'"
        ),
        0
    );
}

fn a_render_error_is_unit_coverage_and_the_visual_job_succeeds_partial() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let out = figlens(&["index", "visual", "--id", ws, "--scope", "0:0"])
        .env("FIGLENS_TEST_RENDER_FAIL", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["jobs"][0]["state"], "succeeded");
    let conn = db(&prepared);
    let layer: (String, i64) = conn
        .query_row(
            "SELECT state, refused FROM model_layers WHERE profile_id = 'visual-hash-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(layer, ("partial".to_owned(), 1));
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM visual_units WHERE error IS NOT NULL"
        ),
        1
    );
}

/// With a vision profile, rerunning `index visual` on a layer a render error left partial renders
/// the unit again and then embeds it, so both layers end ready.
fn rerunning_a_partial_vision_layer_renders_then_embeds_what_it_left_out() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    configured_vision(&dir);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let visual = ["index", "visual", "--id", ws, "--scope", "0:0"];
    let out = figlens(&visual)
        .env("FIGLENS_TEST_RENDER_FAIL", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let conn = db(&prepared);
    let states = |conn: &rusqlite::Connection| {
        let mut stmt = conn
            .prepare(&format!("SELECT state FROM model_layers WHERE policy = '{VISUAL_POLICY}' ORDER BY profile_id = 'visual-hash-1' DESC"))
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
    };
    assert_eq!(states(&conn), ["partial", "partial"]);
    let refs = format!("SELECT count(*) FROM model_refs WHERE policy = '{VISUAL_POLICY}'");
    assert_eq!(count(&conn, &refs), 0);
    assert_eq!(cli(&visual)["jobs"][0]["state"], "succeeded");
    assert_eq!(states(&conn), ["ready", "ready"]);
    assert!(count(&conn, &refs) > 0);
}

fn index_visual_without_a_published_scope_names_the_refresh_step() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    let storage = figlens::workspace::storage(None).unwrap();
    let select = figlens::workspace::Select::Id(prepared["workspaceId"].as_str().unwrap().into());
    let err = figlens::workspace::jobs::visual(&storage, &select, None, Some("0:1"), None)
        .err()
        .unwrap();
    let err = err.downcast_ref::<figlens::FigError>().unwrap();
    let step = &err.recovery().unwrap()[0];
    assert_eq!(
        (
            step["arguments"]["action"].as_str(),
            step["arguments"]["scope"].as_str()
        ),
        (Some("refresh"), Some("0:1"))
    );
}

fn an_interrupted_visual_job_is_retried_as_visual() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let (mut owner, hold) = held_visual(&dir, ws, "render");
    // A second caller joins the live job, then its owner dies.
    let joiner = figlens(&["index", "visual", "--id", ws, "--scope", "0:0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let conn = db(&prepared);
    let end = Instant::now() + Duration::from_secs(60);
    while count(
        &conn,
        "SELECT count(*) FROM jobs WHERE kind = 'visual' AND shared = 1",
    ) == 0
        && Instant::now() < end
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    owner.kill().unwrap();
    owner.wait().unwrap();
    std::fs::remove_file(&hold).unwrap();
    let out = joiner.wait_with_output().unwrap();
    assert!(out.status.success());
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let job = &report["jobs"][0];
    assert_eq!(
        (
            job["kind"].as_str(),
            job["state"].as_str(),
            job["attempt"].as_i64()
        ),
        (Some("visual"), Some("succeeded"), Some(2))
    );
}

fn index_embed_without_a_profile_is_mode_unavailable() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, false);
    let storage = figlens::workspace::storage(None).unwrap();
    let select = figlens::workspace::Select::Id(prepared["workspaceId"].as_str().unwrap().into());
    let err = figlens::workspace::jobs::embed(&storage, &select, None, Some("0:0"), None)
        .err()
        .unwrap();
    let kind = err
        .downcast_ref::<figlens::FigError>()
        .map(figlens::FigError::kind);
    assert_eq!(kind, Some(figlens::ErrorKind::ModeUnavailable));
}

fn a_cli_build_with_a_profile_lists_the_embed_instead_of_queueing_it() {
    let dir = test_support::TestDir::new();
    let (prepared, _) = indexed(&dir, true);
    let steps = prepared["job"]["nextSteps"].as_array().unwrap();
    assert!(
        steps.iter().any(|s| s["arguments"]["action"] == "embed"),
        "{steps:?}"
    );
    assert_eq!(
        count(
            &db(&prepared),
            "SELECT count(*) FROM jobs WHERE kind = 'embed'"
        ),
        0
    );
}

#[path = "../scripts/make-corpus.rs"]
#[allow(dead_code)]
mod corpus;

fn semantic_request(query: &str) -> figlens::search::Request {
    figlens::search::Request {
        query: query.into(),
        scope: "0:0".into(),
        types: Vec::new(),
        include_hidden: false,
        include_internal: false,
        limit: 5,
        cursor: None,
    }
}

fn refs(reply: &serde_json::Value) -> Vec<serde_json::Value> {
    reply["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["ref"]["nodeId"].clone())
        .collect()
}

fn one_process_keeps_two_workspaces_layers_apart() {
    let dir = test_support::TestDir::new();
    let (first, _) = indexed(&dir, true);
    let other = std::path::absolute(dir.join("corpus.fig")).unwrap();
    corpus::write(other.as_os_str(), false).unwrap();
    let second = cli(&[
        "index",
        "prepare",
        other.to_str().unwrap(),
        "--scope",
        "0:0",
    ]);
    for ws in [&first, &second] {
        cli(&[
            "index",
            "embed",
            "--id",
            ws["workspaceId"].as_str().unwrap(),
            "--scope",
            "0:0",
        ]);
    }
    let storage = figlens::workspace::storage(None).unwrap();
    let no = AtomicBool::new(false);
    let search = |ws: &serde_json::Value| {
        let select = figlens::workspace::Select::Id(ws["workspaceId"].as_str().unwrap().into());
        figlens::workspace::query::search_mode(
            &storage,
            &select,
            &[],
            &semantic_request("task"),
            Mode::Semantic,
            &no,
        )
        .unwrap()
    };
    // The first workspace's layer is cached first; the second must rank its own records.
    search(&first);
    let got = search(&second);
    let alone = figlens::search::semantic::search(
        &other,
        &semantic_request("task"),
        Mode::Semantic,
        &storage,
        &no,
    )
    .unwrap();
    assert_eq!(refs(&got), refs(&alone));
}

fn a_workspace_hybrid_without_a_model_pages_without_a_cursor() {
    let dir = test_support::TestDir::new();
    indexed(&dir, false);
    let other = std::path::absolute(dir.join("corpus.fig")).unwrap();
    corpus::write(other.as_os_str(), false).unwrap();
    let other = other.to_str().unwrap();
    cli(&["index", "prepare", other, "--scope", "0:0"]);
    // Three layers say "chip": a text page of one would have more.
    let got = cli(&[
        "search", "--file", other, "chip", "--mode", "hybrid", "--limit", "1",
    ]);
    assert_eq!(got["query"]["usedModes"], json!(["text"]));
    assert_eq!(
        (got["hasMore"].as_bool(), got["nextCursor"].is_null()),
        (Some(true), true)
    );
    assert_eq!(got["coverage"]["complete"], false);
}

fn the_watch_runner_embeds_a_scope_it_refreshed() {
    use std::io::BufRead;
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, true);
    cli(&[
        "index",
        "track",
        "--file",
        fig.to_str().unwrap(),
        "--scope",
        "0:0",
    ]);
    let mut holder = figlens(&[
        "watch",
        "run",
        "--file",
        fig.to_str().unwrap(),
        "--scope",
        "0:0",
    ])
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::null())
    .spawn()
    .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(holder.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("active"), "{line}");
    // A save the runner refreshes; its publication then needs a model layer.
    let next = std::path::absolute(dir.join("next.fig")).unwrap();
    corpus::write(next.as_os_str(), false).unwrap();
    std::fs::rename(&next, &fig).unwrap();
    let conn = db(&prepared);
    let end = Instant::now() + Duration::from_secs(60);
    let ready = || {
        count(
            &conn,
            "SELECT count(*) FROM model_layers WHERE state = 'ready'",
        ) > 0
    };
    while !ready() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(200));
    }
    drop(holder.stdin.take());
    holder.wait().unwrap();
    assert!(
        ready(),
        "the runner left the refreshed scope without a model layer"
    );
}

fn a_schema_8_workspace_reads_its_model_layer_as_pending() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, true);
    let path = prepared["paths"]["database"].as_str().unwrap();
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch("DROP TABLE visual_units; DROP TABLE visual_rasters; DROP TABLE model_vectors; DROP TABLE model_refs; DROP TABLE model_layers; PRAGMA user_version = 8;")
        .unwrap();
    let got = cli(&[
        "search",
        "--file",
        fig.to_str().unwrap(),
        "task",
        "--mode",
        "semantic",
    ]);
    assert_eq!(got["coverage"]["layers"]["semantic"]["state"], "pending");
}

fn status_names_a_changed_or_missing_runtime_and_how_to_configure_again() {
    let dir = test_support::TestDir::new();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe {
        std::env::set_var(
            "XDG_CONFIG_HOME",
            std::path::absolute(dir.join("config")).unwrap(),
        )
    };
    let storage = figlens::workspace::storage(None).unwrap();
    let (model, files) = model(&dir, "weights");
    let files: &'static [(&str, &str)] = Box::leak(
        files
            .into_iter()
            .map(|(n, d)| (n, &*Box::leak(d.into_boxed_str())))
            .collect(),
    );
    let k = profile::Known {
        name: "fake",
        model: "fake",
        revision: "0",
        license: "MIT",
        modality: "text",
        files,
    };
    let runtime =
        std::path::absolute(dir.join(&format!("runtime{}", std::env::consts::EXE_SUFFIX))).unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), &runtime).unwrap();
    profile::configure(
        &storage,
        &k,
        &model,
        Some(&runtime),
        &AtomicBool::new(false),
    )
    .unwrap();
    let code = || profile::status(&storage).unwrap()["profiles"][0].clone();
    assert_eq!(code()["state"], "ready");
    // An upgrade replaces the runtime.
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&runtime)
        .unwrap()
        .write_all(b"\0")
        .unwrap();
    let changed = code();
    assert_eq!(changed["code"], "runtime_changed");
    assert_eq!(changed["recovery"][0]["arguments"]["action"], "configure");
    std::fs::remove_file(&runtime).unwrap();
    assert_eq!(code()["code"], "runtime_missing");
}

/// `figlens preview` of a design whose model layer is built, with the fake profile's child now
/// hanging, and one viewer semantic search in flight in a thread. Returns the viewer, its
/// `(authority, token)`, the model children's pids, the design and the search thread.
#[cfg(target_os = "linux")]
fn preview_with_a_hung_query(
    dir: &test_support::TestDir,
) -> (
    std::process::Child,
    (String, String),
    Vec<String>,
    PathBuf,
    std::thread::JoinHandle<String>,
) {
    use std::io::BufRead;
    let (prepared, fig) = indexed(dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    let pids = std::path::absolute(dir.join("pids")).unwrap();
    std::fs::create_dir_all(&pids).unwrap();
    let mut viewer = figlens(&["preview", fig.to_str().unwrap(), "--port", "0"])
        .env("SEMANTIC_CHILD_MODE", "hang")
        .env("SEMANTIC_CHILD_PIDS", &pids)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = std::io::BufReader::new(viewer.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let url = line.trim().strip_prefix("Preview: http://").unwrap();
    let (authority, token) = url.trim_end_matches('/').split_once('/').unwrap();
    let at = (authority.to_owned(), token.to_owned());
    let query = at.clone();
    let search = std::thread::spawn(move || {
        viewer_get(
            &query,
            "search/1?q=task&mode=semantic&scope=0:0&requestId=held",
        )
    });
    let children = children(&pids, 1);
    assert_eq!(children.len(), 1, "the query never started its model child");
    (viewer, at, children, fig, search)
}

#[cfg(target_os = "linux")]
fn viewer_get((authority, token): &(String, String), route: &str) -> String {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(authority).unwrap();
    // A viewer that never answers fails the test instead of hanging it.
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        stream,
        "GET /{token}/{route} HTTP/1.1\r\nHost: {authority}\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[cfg(target_os = "linux")]
fn enable_of_a_scope_too_large_to_search_starts_no_embed() {
    use std::io::{BufRead, Write};
    let dir = test_support::TestDir::new();
    let (_, fig) = indexed(&dir, true);
    let mut viewer = figlens(&["preview", fig.to_str().unwrap(), "--port", "0"])
        .env("FIGLENS_TEST_QUERY_RECORDS", "1")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = std::io::BufReader::new(viewer.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let url = line.trim().strip_prefix("Preview: http://").unwrap();
    let (authority, token) = url.trim_end_matches('/').split_once('/').unwrap();
    let at = (authority.to_owned(), token.to_owned());
    let body = r#"{"scope":"0:0"}"#;
    let mut stream = std::net::TcpStream::connect(authority).unwrap();
    write!(
        stream,
        "POST /{token}/enable/1 HTTP/1.1\r\nHost: {authority}\r\nOrigin: http://{authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let begun = Instant::now();
    let job = loop {
        let reply = viewer_get(&at, "semantic/1?scope=0:0");
        let body = reply.split_once("\r\n\r\n").unwrap().1;
        let state: serde_json::Value = serde_json::from_str(body).unwrap();
        if state["job"]["running"] == false {
            break state["job"]["report"].clone();
        }
        assert!(begun.elapsed() < Duration::from_secs(30), "{state}");
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = viewer.kill();
    let _ = viewer.wait();
    assert_eq!(job["index"]["searchable"], false, "{job}");
    assert_ne!(job["kind"], "embed", "{job}");
}

#[cfg(target_os = "linux")]
fn a_save_stops_the_viewers_hung_semantic_query_and_serves_the_new_revision() {
    let dir = test_support::TestDir::new();
    let (mut viewer, at, children, fig, search) = preview_with_a_hung_query(&dir);
    let file = std::fs::File::options().write(true).open(&fig).unwrap();
    file.set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    let begun = Instant::now();
    let revision = viewer_get(&at, "revision");
    assert!(revision.contains("\"generation\":2"), "{revision}");
    assert!(
        begun.elapsed() < Duration::from_secs(5),
        "{:?}",
        begun.elapsed()
    );
    assert!(search.join().unwrap().contains("error"));
    assert!(
        all_gone(&children),
        "model child {children:?} still running"
    );
    let _ = viewer.kill();
    let _ = viewer.wait();
}

#[cfg(target_os = "linux")]
fn a_signal_stops_the_viewers_hung_semantic_query_before_it_exits() {
    let dir = test_support::TestDir::new();
    let (mut viewer, _, children, _, search) = preview_with_a_hung_query(&dir);
    let begun = Instant::now();
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &viewer.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let status = viewer.wait().unwrap();
    assert!(status.success(), "{status:?}");
    assert!(
        begun.elapsed() < Duration::from_secs(5),
        "{:?}",
        begun.elapsed()
    );
    let _ = search.join();
    assert!(
        all_gone(&children),
        "model child {children:?} still running"
    );
}

#[cfg(target_os = "linux")]
fn a_viewer_cancel_stops_its_model_request_without_ending_the_revision() {
    use std::io::{Read, Write};
    let dir = test_support::TestDir::new();
    let (mut viewer, at, children, _, search) = preview_with_a_hung_query(&dir);
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (authority, token) = &at;
        let mut stream = std::net::TcpStream::connect(authority).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let body = r#"{"requestId":"held"}"#;
        let begun = Instant::now();
        write!(stream, "POST /{token}/cancel/1 HTTP/1.1\r\nHost: {authority}\r\nOrigin: http://{authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.contains("\"accepted\":true"), "{response}");
        assert!(search.join().unwrap().contains("Cancelled"));
        assert!(
            all_gone(&children),
            "model child {children:?} still running"
        );
        assert!(
            begun.elapsed() < Duration::from_secs(2),
            "{:?}",
            begun.elapsed()
        );
        assert!(viewer_get(&at, "revision").contains("\"generation\":1"));
        assert!(viewer_get(&at, "search/1?q=task").contains("results"));
    }));
    // Stop even a failed assertion's in-flight request before its fixture owner cleans up.
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &viewer.id().to_string()])
        .status();
    let _ = viewer.wait();
    assert!(checked.is_ok(), "viewer cancellation regression");
}

/// The fixture's text `READY` and its siblings share the scope `Examples / First success / Card`;
/// no name or text holds it.
const SCOPE: &str = "Examples / First success / Card";

fn scope_context_alone_finds_a_layer_and_names_the_scope_field() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, true);
    let storage = figlens::workspace::storage(None).unwrap();
    let no = AtomicBool::new(false);
    let stateless = figlens::search::semantic::search(
        Path::new(FIG),
        &request(SCOPE, 1, None),
        Mode::Semantic,
        &storage,
        &no,
    )
    .unwrap();
    let ws = prepared["workspaceId"].as_str().unwrap();
    cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    let stored = cli(&[
        "search",
        "--file",
        fig.to_str().unwrap(),
        "--mode",
        "semantic",
        "--limit",
        "1",
        "--",
        SCOPE,
    ]);
    for got in [&stateless, &stored] {
        let first = &got["results"][0];
        assert_eq!(
            (&first["ref"]["nodeId"], &first["matches"]),
            (
                &json!("0:3"),
                &json!([{"field": "scope", "chunk": 0, "basis": "semantic"}])
            ),
            "{got}"
        );
        let layer = &got["coverage"]["layers"]["semantic"];
        assert_eq!(
            (&layer["state"], &layer["inputs"]),
            (
                &json!("ready"),
                &json!(["name", "text", "properties", "scope"])
            )
        );
    }
}

fn an_old_policy_layer_is_pending_and_embedding_again_reuses_unchanged_vectors() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let log = std::path::absolute(dir.join("embed.log")).unwrap();
    // SAFETY: this harness runs one test at a time on the main thread.
    unsafe { std::env::set_var("SEMANTIC_EMBED_LOG", &log) };
    cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    // As a name-and-text layer left it: its policy, and no vector of a scope-only text.
    let scope_only = ["Examples / First success", SCOPE];
    let path = prepared["paths"]["database"].as_str().unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "UPDATE model_layers SET policy = 'chunks-400-name-text-1';
         UPDATE model_refs SET policy = 'chunks-400-name-text-1';",
    )
    .unwrap();
    for text in scope_only {
        let hash = Sha256::digest(text).to_vec();
        conn.execute("DELETE FROM model_vectors WHERE text_hash = ?1", [&hash])
            .unwrap();
        conn.execute("DELETE FROM model_refs WHERE text_hash = ?1", [&hash])
            .unwrap();
    }
    let fig = fig.to_str().unwrap();
    let pending = cli(&["search", "--file", fig, "task", "--mode", "semantic"]);
    assert_eq!(
        pending["coverage"]["layers"]["semantic"]["state"],
        "pending"
    );
    assert!(
        pending["nextSteps"].to_string().contains("\"embed\""),
        "{pending}"
    );
    let before = std::fs::read_to_string(&log).unwrap();
    let again = cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    assert_eq!(again["jobs"][0]["state"], "succeeded");
    // Only the two scope texts reach the model; every other chunk keeps its stored vector.
    let after = std::fs::read_to_string(&log).unwrap();
    assert_eq!(&after[before.len()..], "load\nbatch 2\n");
    let ready = cli(&["search", "--file", fig, "task", "--mode", "semantic"]);
    assert_eq!(ready["coverage"]["layers"]["semantic"]["state"], "ready");
    // SAFETY: as above.
    unsafe { std::env::remove_var("SEMANTIC_EMBED_LOG") };
}

fn changes_show_the_model_layer_and_a_profile_change_records_no_revision() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed(&dir, true);
    let ws = prepared["workspaceId"].as_str().unwrap();
    let fig = fig.to_str().unwrap();
    cli(&["index", "track", "--file", fig, "--scope", "0:0"]);
    let conn = db(&prepared);
    let generation = count(&conn, "SELECT gen FROM published WHERE scope = '0:0'");
    let model =
        || cli(&["changes", "--file", fig, "--scope", "0:0"])["tracking"][0]["model"].clone();
    let first = figlens::semantic::profile::active(&figlens::workspace::storage(None).unwrap())
        .unwrap()
        .unwrap()
        .id;
    let policy = figlens::workspace::model::POLICY;
    let layer = |state: &str, profile: &serde_json::Value| json!({"state": state, "profileId": profile, "policy": policy, "generation": generation});
    assert_eq!(model(), layer("pending", &json!(first)));
    cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    assert_eq!(model(), layer("ready", &json!(first)));
    let revisions = count(&conn, "SELECT count(*) FROM revisions");
    // Another profile: its layer is not embedded yet, which is coverage, not a design change.
    let storage = configured_with(&dir, "other weights");
    let second = figlens::semantic::profile::active(&storage)
        .unwrap()
        .unwrap()
        .id;
    assert_ne!(second, first);
    assert_eq!(model(), layer("pending", &json!(second)));
    figlens::semantic::profile::remove(&storage, "fake").unwrap();
    let mut gone = layer("unavailable", &serde_json::Value::Null);
    gone["reason"] = json!("no_profile");
    assert_eq!(model(), gone);
    assert_eq!(count(&conn, "SELECT count(*) FROM revisions"), revisions);
}

/// The mapping fixture with `--properties`, as `cargo test` builds the example: `First button`
/// (0:2) overrides `Label` and `Show icon`, `Second button` (0:3) keeps their defaults.
fn properties_fig(dir: &test_support::TestDir) -> PathBuf {
    let example = Path::new(env!("CARGO_BIN_EXE_figlens"))
        .parent()
        .unwrap()
        .join("examples")
        .join(format!("mapping-fixture{}", std::env::consts::EXE_SUFFIX));
    let path = std::path::absolute(dir.join("properties.fig")).unwrap();
    let made = std::process::Command::new(example)
        .arg("--properties")
        .arg(&path)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    path
}

/// The stored `records.props` of node `id` in the published generation of scope `0:0`.
fn stored_props(conn: &rusqlite::Connection, id: &str) -> Option<String> {
    conn.query_row(
        "SELECT r.props FROM records r JOIN published p ON p.gen = r.gen AND p.scope = '0:0'
         WHERE r.node_id = ?1",
        [id],
        |r| r.get(0),
    )
    .unwrap()
}

fn an_instance_property_override_is_stored_and_found_with_its_field() {
    let dir = test_support::TestDir::new();
    let (prepared, fig) = indexed_from(&dir, true, &properties_fig(&dir));
    let conn = db(&prepared);
    assert_eq!(
        stored_props(&conn, "0:2").as_deref(),
        Some(r#"[["Label","Pay now"],["Show icon","false"]]"#)
    );
    assert_eq!(
        stored_props(&conn, "0:3").as_deref(),
        Some(r#"[["Label","Button"],["Show icon","true"]]"#)
    );
    // A layer that is no instance is indexed as having none, not as unknown.
    assert_eq!(stored_props(&conn, "0:1").as_deref(), Some("[]"));
    let ws = prepared["workspaceId"].as_str().unwrap();
    cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
    // The fake model's vectors are equal only for equal character bags: the override's line.
    let query = "Label: Pay now; Show icon: false";
    let storage = figlens::workspace::storage(None).unwrap();
    let no = AtomicBool::new(false);
    let stateless = figlens::search::semantic::search(
        &fig,
        &request(query, 1, None),
        Mode::Semantic,
        &storage,
        &no,
    )
    .unwrap();
    let stored = cli(&[
        "search",
        "--file",
        fig.to_str().unwrap(),
        "--mode",
        "semantic",
        "--limit",
        "1",
        "--",
        query,
    ]);
    for got in [&stateless, &stored] {
        let first = &got["results"][0];
        assert_eq!(
            (&first["ref"]["nodeId"], &first["matches"]),
            (
                &json!("0:2"),
                &json!([{"field": "properties", "chunk": 0, "basis": "semantic"}])
            ),
            "{got}"
        );
    }
}

/// A rebuild step for scope `0:0` among `reply`'s next steps, and no embed step.
fn names_rebuild_not_embed(reply: &serde_json::Value) {
    let actions: Vec<&serde_json::Value> = reply["nextSteps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| &s["arguments"]["action"])
        .collect();
    assert!(
        actions.contains(&&json!("rebuild")) && !actions.contains(&&json!("embed")),
        "{reply}"
    );
}

fn older_schema_workspaces_read_without_migrating_and_upgrade_keeping_their_data() {
    for schema in [9, 10] {
        let dir = test_support::TestDir::new();
        let (prepared, fig) = indexed_from(&dir, true, &properties_fig(&dir));
        let ws = prepared["workspaceId"].as_str().unwrap();
        cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
        let path = prepared["paths"]["database"].as_str().unwrap();
        let conn = rusqlite::Connection::open(path).unwrap();
        // As that schema left it: no property column, and before 10 no visual tables.
        conn.execute_batch(
            "ALTER TABLE records DROP COLUMN props;
             INSERT INTO visual_rasters VALUES (x'01', 'p', x'02', x'03');",
        )
        .unwrap();
        if schema == 9 {
            conn.execute_batch(
                "DROP TABLE visual_units; DROP TABLE visual_rasters; DROP INDEX jobs_visual;",
            )
            .unwrap();
        }
        conn.execute_batch(&format!("PRAGMA user_version = {schema};"))
            .unwrap();
        let one = |sql: &str| -> serde_json::Value {
            conn.query_row(sql, [], |r| r.get::<_, rusqlite::types::Value>(0))
                .map(|v| match v {
                    rusqlite::types::Value::Integer(i) => json!(i),
                    rusqlite::types::Value::Text(t) => json!(t),
                    other => json!(format!("{other:?}")),
                })
                .unwrap()
        };
        let kept = |conn_one: &dyn Fn(&str) -> serde_json::Value| {
            [
                "SELECT count(*) FROM sources",
                "SELECT value FROM meta WHERE key = 'incarnation'",
                "SELECT group_concat(name || '|' || ifnull(text, ''), ',') FROM records",
                "SELECT count(*) FROM model_vectors",
                "SELECT count(*) FROM model_layers",
            ]
            .map(conn_one)
        };
        let before = kept(&one);
        let rasters = (schema == 10).then(|| one("SELECT count(*) FROM visual_rasters"));
        let fig = fig.to_str().unwrap();
        // Read-only: text and semantic search answer without the column and migrate nothing.
        let text = cli(&["search", "--file", fig, "button"]);
        assert!(
            text["results"].as_array().is_some_and(|r| !r.is_empty()),
            "{text}"
        );
        let semantic = cli(&["search", "--file", fig, "button", "--mode", "semantic"]);
        let layer = &semantic["coverage"]["layers"]["semantic"]["sources"][0];
        assert_ne!(layer["state"], "ready", "{semantic}");
        assert_eq!(
            layer["reasons"][0]["code"], "properties_not_indexed",
            "{semantic}"
        );
        names_rebuild_not_embed(&semantic);
        assert_eq!(one("PRAGMA user_version"), json!(schema));
        // A write upgrades in place, keeping every row; embedding an index stored before the
        // column still ends partial and names the rebuild, never another embed.
        cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
        assert_eq!(one("PRAGMA user_version"), json!(11));
        assert_eq!(kept(&one), before);
        if let Some(rasters) = rasters {
            assert_eq!(one("SELECT count(*) FROM visual_rasters"), rasters);
        }
        assert_eq!(
            one("SELECT count(*) FROM records WHERE props IS NOT NULL"),
            json!(0)
        );
        let again = cli(&["search", "--file", fig, "button", "--mode", "semantic"]);
        assert_eq!(
            again["coverage"]["layers"]["semantic"]["sources"][0]["state"],
            "partial"
        );
        names_rebuild_not_embed(&again);
        // A refresh that keeps the unchanged generation proposes no embed it cannot finish.
        let refreshed = cli(&["index", "refresh", "--id", ws, "--scope", "0:0"]);
        let proposes_embed = refreshed["nextSteps"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| s["arguments"]["action"] == "embed");
        assert!(!proposes_embed, "{refreshed}");
        // The rebuild indexes the properties; one embed then completes the layer.
        cli(&["index", "rebuild", "--id", ws, "--scope", "0:0"]);
        cli(&["index", "embed", "--id", ws, "--scope", "0:0"]);
        let ready = cli(&["search", "--file", fig, "button", "--mode", "semantic"]);
        assert_eq!(
            ready["coverage"]["layers"]["semantic"]["state"], "ready",
            "{ready}"
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let [_, worker, dir, job] = args.as_slice()
        && worker == "__model-worker"
    {
        std::process::exit(if model_worker(dir, job) { 0 } else { 1 });
    }
    if let [_, worker, dir, job] = args.as_slice()
        && worker == "__visual-worker"
    {
        std::process::exit(if visual_worker(dir, job) { 0 } else { 1 });
    }
    // `__child <mode>` from `start`, or `<model-dir>` alone as a configured profile runs it.
    if args.get(1).map(String::as_str) == Some("__child") {
        child(&args[2]).unwrap();
        return;
    }
    if args.len() == 2 && Path::new(&args[1]).is_dir() {
        // Started by figlens as a configured profile: the test chooses its mode and learns its pid.
        if let Ok(file) = std::env::var("SEMANTIC_CHILD_PID") {
            std::fs::write(file, std::process::id().to_string()).unwrap();
        }
        if let Ok(dir) = std::env::var("SEMANTIC_CHILD_PIDS") {
            std::fs::write(Path::new(&dir).join(std::process::id().to_string()), "").unwrap();
        }
        child(&std::env::var("SEMANTIC_CHILD_MODE").unwrap_or("ok".into())).unwrap();
        return;
    }
    #[allow(unused_mut)]
    let mut tests: Vec<(&str, fn())> = vec![
        (
            "runtime_embeds_images_and_refuses_bad_batches",
            runtime_embeds_images_and_refuses_bad_batches,
        ),
        (
            "a_text_child_refuses_images_and_keeps_serving",
            a_text_child_refuses_images_and_keeps_serving,
        ),
        (
            "cancel_kills_a_hung_vision_child",
            cancel_kills_a_hung_vision_child,
        ),
        (
            "rerunning_a_partial_vision_layer_renders_then_embeds_what_it_left_out",
            rerunning_a_partial_vision_layer_renders_then_embeds_what_it_left_out,
        ),
        (
            "text_and_image_children_stay_warm_side_by_side",
            text_and_image_children_stay_warm_side_by_side,
        ),
        (
            "a_partial_vision_layer_uses_hashes_without_starting_the_model",
            a_partial_vision_layer_uses_hashes_without_starting_the_model,
        ),
        (
            "vision_ranks_when_ready_and_the_hash_takes_over_when_the_model_fails",
            vision_ranks_when_ready_and_the_hash_takes_over_when_the_model_fails,
        ),
        (
            "an_image_model_failure_is_not_a_refusal",
            an_image_model_failure_is_not_a_refusal,
        ),
        (
            "runtime_refuses_non_finite_or_wrong_dimension_image_vectors",
            runtime_refuses_non_finite_or_wrong_dimension_image_vectors,
        ),
        (
            "each_search_selects_only_its_own_modality",
            each_search_selects_only_its_own_modality,
        ),
        (
            "an_instance_property_override_is_stored_and_found_with_its_field",
            an_instance_property_override_is_stored_and_found_with_its_field,
        ),
        (
            "older_schema_workspaces_read_without_migrating_and_upgrade_keeping_their_data",
            older_schema_workspaces_read_without_migrating_and_upgrade_keeping_their_data,
        ),
        (
            "scope_context_alone_finds_a_layer_and_names_the_scope_field",
            scope_context_alone_finds_a_layer_and_names_the_scope_field,
        ),
        (
            "an_old_policy_layer_is_pending_and_embedding_again_reuses_unchanged_vectors",
            an_old_policy_layer_is_pending_and_embedding_again_reuses_unchanged_vectors,
        ),
        (
            "changes_show_the_model_layer_and_a_profile_change_records_no_revision",
            changes_show_the_model_layer_and_a_profile_change_records_no_revision,
        ),
        (
            "runtime_embeds_and_keeps_serving_after_a_refusal",
            runtime_embeds_and_keeps_serving_after_a_refusal,
        ),
        (
            "runtime_refuses_non_finite_or_wrong_dimension_vectors",
            runtime_refuses_non_finite_or_wrong_dimension_vectors,
        ),
        (
            "cancel_kills_a_hung_child_and_waits_for_it",
            cancel_kills_a_hung_child_and_waits_for_it,
        ),
        (
            "cancel_stops_a_child_that_never_reads_a_full_batch",
            cancel_stops_a_child_that_never_reads_a_full_batch,
        ),
        (
            "stop_ends_the_child_when_stdin_closes",
            stop_ends_the_child_when_stdin_closes,
        ),
        #[cfg(target_os = "linux")]
        (
            "cancel_kills_the_childs_process_group",
            cancel_kills_the_childs_process_group,
        ),
        (
            "profile_id_changes_with_any_model_file",
            profile_id_changes_with_any_model_file,
        ),
        (
            "configure_records_a_verified_profile_and_remove_forgets_it",
            configure_records_a_verified_profile_and_remove_forgets_it,
        ),
        (
            "configure_refuses_files_that_are_not_the_pinned_model",
            configure_refuses_files_that_are_not_the_pinned_model,
        ),
        (
            "warm_runtime_is_reused_across_requests",
            warm_runtime_is_reused_across_requests,
        ),
        (
            "semantic_search_pages_by_meaning_without_text_spans",
            semantic_search_pages_by_meaning_without_text_spans,
        ),
        (
            "without_a_profile_hybrid_says_why_and_semantic_refuses",
            without_a_profile_hybrid_says_why_and_semantic_refuses,
        ),
        (
            "mcp_hybrid_without_a_profile_reuses_the_text_index",
            mcp_hybrid_without_a_profile_reuses_the_text_index,
        ),
        (
            "a_changed_model_file_is_refused_before_the_child_starts",
            a_changed_model_file_is_refused_before_the_child_starts,
        ),
        (
            "workspace_semantic_search_says_the_layer_is_pending_and_names_the_embed_step",
            workspace_semantic_search_says_the_layer_is_pending_and_names_the_embed_step,
        ),
        (
            "workspace_semantic_search_pages_a_built_layer",
            workspace_semantic_search_pages_a_built_layer,
        ),
        (
            "a_transient_model_error_fails_the_embed_without_refusing_texts",
            a_transient_model_error_fails_the_embed_without_refusing_texts,
        ),
        (
            "one_process_keeps_two_workspaces_layers_apart",
            one_process_keeps_two_workspaces_layers_apart,
        ),
        (
            "a_schema_8_workspace_reads_its_model_layer_as_pending",
            a_schema_8_workspace_reads_its_model_layer_as_pending,
        ),
        (
            "a_workspace_hybrid_without_a_model_pages_without_a_cursor",
            a_workspace_hybrid_without_a_model_pages_without_a_cursor,
        ),
        (
            "the_watch_runner_embeds_a_scope_it_refreshed",
            the_watch_runner_embeds_a_scope_it_refreshed,
        ),
        (
            "index_track_does_not_wait_for_a_running_embed",
            index_track_does_not_wait_for_a_running_embed,
        ),
        (
            "a_cancelled_configure_reports_cancelled_and_records_nothing",
            a_cancelled_configure_reports_cancelled_and_records_nothing,
        ),
        (
            "status_names_a_changed_or_missing_runtime_and_how_to_configure_again",
            status_names_a_changed_or_missing_runtime_and_how_to_configure_again,
        ),
        #[cfg(unix)]
        (
            "a_fifo_model_file_is_refused_without_blocking",
            a_fifo_model_file_is_refused_without_blocking,
        ),
        #[cfg(target_os = "linux")]
        (
            "mcp_cancel_stops_an_in_flight_semantic_search_and_its_child",
            mcp_cancel_stops_an_in_flight_semantic_search_and_its_child,
        ),
        #[cfg(target_os = "linux")]
        (
            "mcp_end_of_input_stops_an_in_flight_semantic_search_and_its_child",
            mcp_end_of_input_stops_an_in_flight_semantic_search_and_its_child,
        ),
        #[cfg(target_os = "linux")]
        (
            "enable_of_a_scope_too_large_to_search_starts_no_embed",
            enable_of_a_scope_too_large_to_search_starts_no_embed,
        ),
        #[cfg(target_os = "linux")]
        (
            "a_save_stops_the_viewers_hung_semantic_query_and_serves_the_new_revision",
            a_save_stops_the_viewers_hung_semantic_query_and_serves_the_new_revision,
        ),
        #[cfg(target_os = "linux")]
        (
            "a_signal_stops_the_viewers_hung_semantic_query_before_it_exits",
            a_signal_stops_the_viewers_hung_semantic_query_before_it_exits,
        ),
        #[cfg(target_os = "linux")]
        (
            "mcp_cancel_reaches_a_running_call_after_another_lane_answers_its_id",
            mcp_cancel_reaches_a_running_call_after_another_lane_answers_its_id,
        ),
        #[cfg(target_os = "linux")]
        (
            "mcp_end_of_input_ends_queued_model_calls_too",
            mcp_end_of_input_ends_queued_model_calls_too,
        ),
        (
            "embed_job_publishes_a_layer_and_later_ones_reuse_its_vectors",
            embed_job_publishes_a_layer_and_later_ones_reuse_its_vectors,
        ),
        (
            "cancel_of_a_running_embed_kills_its_worker_and_marks_the_layer_failed",
            cancel_of_a_running_embed_kills_its_worker_and_marks_the_layer_failed,
        ),
        (
            "a_newer_publication_fences_out_a_running_embed",
            a_newer_publication_fences_out_a_running_embed,
        ),
        (
            "an_mcp_text_build_queues_and_runs_its_embed_on_the_model_lane",
            an_mcp_text_build_queues_and_runs_its_embed_on_the_model_lane,
        ),
        (
            "index_embed_without_a_profile_is_mode_unavailable",
            index_embed_without_a_profile_is_mode_unavailable,
        ),
        (
            "a_cli_build_with_a_profile_lists_the_embed_instead_of_queueing_it",
            a_cli_build_with_a_profile_lists_the_embed_instead_of_queueing_it,
        ),
        (
            "a_hash_only_visual_job_publishes_a_ready_hash_layer",
            a_hash_only_visual_job_publishes_a_ready_hash_layer,
        ),
        (
            "a_vision_visual_job_writes_refs_and_vectors_and_reuses_them_after_a_rebuild",
            a_vision_visual_job_writes_refs_and_vectors_and_reuses_them_after_a_rebuild,
        ),
        (
            "cancel_of_a_running_visual_job_kills_its_worker_and_marks_the_layer_failed",
            cancel_of_a_running_visual_job_kills_its_worker_and_marks_the_layer_failed,
        ),
        (
            "a_newer_publication_fences_out_a_running_visual_job",
            a_newer_publication_fences_out_a_running_visual_job,
        ),
        (
            "a_render_error_is_unit_coverage_and_the_visual_job_succeeds_partial",
            a_render_error_is_unit_coverage_and_the_visual_job_succeeds_partial,
        ),
        (
            "index_visual_without_a_published_scope_names_the_refresh_step",
            index_visual_without_a_published_scope_names_the_refresh_step,
        ),
        (
            "an_interrupted_visual_job_is_retried_as_visual",
            an_interrupted_visual_job_is_retried_as_visual,
        ),
        (
            "a_vision_failure_keeps_an_already_ready_hash_layer_ready",
            a_vision_failure_keeps_an_already_ready_hash_layer_ready,
        ),
        (
            "a_dead_owners_cancelled_visual_job_marks_its_layer_failed",
            a_dead_owners_cancelled_visual_job_marks_its_layer_failed,
        ),
        (
            "a_scope_keeps_its_visual_step_across_two_rebuilds",
            a_scope_keeps_its_visual_step_across_two_rebuilds,
        ),
        (
            "a_partial_visual_layer_is_not_queued_again",
            a_partial_visual_layer_is_not_queued_again,
        ),
        (
            "an_index_too_large_to_search_is_offered_no_model_layer",
            an_index_too_large_to_search_is_offered_no_model_layer,
        ),
        (
            "a_vision_profile_configured_later_names_the_visual_step",
            a_vision_profile_configured_later_names_the_visual_step,
        ),
        (
            "visual_after_submits_and_runs_the_republished_scopes_job",
            visual_after_submits_and_runs_the_republished_scopes_job,
        ),
    ];
    #[cfg(target_os = "linux")]
    tests.push((
        "a_viewer_cancel_stops_its_model_request_without_ending_the_revision",
        a_viewer_cancel_stops_its_model_request_without_ending_the_revision,
    ));
    #[cfg(target_os = "linux")]
    tests.push((
        "mcp_cancel_stops_an_image_search_and_its_vision_child",
        mcp_cancel_stops_an_image_search_and_its_vision_child,
    ));
    #[cfg(feature = "embed")]
    tests.push((
        "a_pinned_siglip_child_matches_the_in_process_model",
        a_pinned_siglip_child_matches_the_in_process_model,
    ));
    if let [_, flag, name] = args.as_slice()
        && flag == "__test"
    {
        // Tests that fail at once share stderr, so each panic says whose it is.
        let (name, print) = (name.clone(), std::panic::take_hook());
        let test = tests.iter().find(|(n, _)| *n == name).unwrap().1;
        std::panic::set_hook(Box::new(move |panic| {
            eprintln!("in test {name}:");
            print(panic);
        }));
        return test();
    }
    let filter = args.iter().skip(1).find(|a| !a.starts_with('-'));
    tests.retain(|(name, _)| filter.is_none_or(|f| name.contains(f.as_str())));
    // The tests keep a core busy and set environment variables, so each gets its own process and
    // as many run at once as there are cores.
    let (next, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(1, |n| n.get()) {
            scope.spawn(|| {
                while let Some((name, _)) = tests.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let status = std::process::Command::new(&args[0])
                        .args(["__test", name])
                        .stdin(std::process::Stdio::null())
                        .status()
                        .unwrap();
                    if status.success() {
                        println!("test {name} ... ok");
                    } else {
                        println!("test {name} ... FAILED ({status})");
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    let failed = failed.into_inner();
    if failed > 0 {
        eprintln!("{failed} failed");
        std::process::exit(1);
    }
}
