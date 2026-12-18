//! The SD card of a homebrew port (`sdmc:/switch/...`): a small NSP plus a `switch/` folder that
//! belongs at the root of the console's SD card (Spider-Man: Edge of Time NX, Mario Kart World
//! [port] and their kin).
//!
//! The engine already mounts it: `nn::fs::MountSdCard` in the host (`hle_fs.c`) points at
//! `$DM_SDCARD`, and the chain sets that to `Documents/games/<title id>/sdmc`
//! (`ibuilder-pipeline` `set_game_env`, beside `DM_SAVE` / `DM_TEMP`). So the store is
//! `Documents/games/<title id>/sdmc/switch/...`, isolated per game, and an IPA export carries it
//! like the game's other files (`ibuilder-export` walks the game folder; the player's seeding
//! treats `sdmc/` as user-owned, so an overwrite install never replaces a file the game or the
//! player changed).
//!
//! A package is paired by directory, at any depth: inside a zip (or a folder), every game
//! container (`.nsp` and kin) pairs with the `switch/` folder sitting in the same directory —
//! `Port/Game.nsp` + `Port/switch/...`, `a/b/c/Game.nsp` + `a/b/c/switch/...`. Several games
//! and several `switch/` trees pair up directory by directory; a game with no `switch/` beside
//! it is an ordinary game import, and a `switch/` with no game beside it pairs with whatever
//! game the caller picked it with. The user imports the zip as it is: nothing is unpacked by
//! hand, extraction streams through a fixed buffer (a package is several GiB), the space it
//! needs is checked before the first byte is written, and progress is reported as bytes land.
//! Re-importing overwrites same-named files and never deletes the rest: a save or a config the
//! game wrote into `switch/` survives, and a failed import leaves no `.part` behind.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::zip::Zip;

/// What an import did.
#[derive(Debug, Default)]
pub struct Report {
    pub files: usize,
    pub bytes: u64,
    /// Game containers found beside the `switch/` tree (names only).
    pub games: Vec<String>,
    pub notes: Vec<String>,
}

/// One game and the `switch/` tree beside it (either side may be absent).
#[derive(Debug, Clone)]
pub struct Pair {
    /// The directory both sit in, relative to the package root ("" at the root).
    pub dir: String,
    /// The game container's file name, when the directory holds one.
    pub game: Option<String>,
    /// Files and uncompressed bytes under that directory's `switch/`.
    pub switch_files: usize,
    pub switch_bytes: u64,
    /// The game container's uncompressed size (0 with no game).
    pub game_bytes: u64,
}

const GAME_EXTS: [&str; 5] = ["nsp", "xci", "nsz", "xcz", "nup"];

fn valid_tid(t: &str) -> bool {
    t.len() == 16 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `Documents/games/<tid>/sdmc`: the folder `DM_SDCARD` names for this game.
pub fn sdmc_dir(docs: &Path, tid: &str) -> PathBuf {
    docs.join("games").join(tid.to_uppercase()).join("sdmc")
}

/// How many files and bytes `sdmc/switch/` holds (0, 0 when the game has none).
pub fn summary(docs: &Path, tid: &str) -> (usize, u64) {
    fn rec(dir: &Path, files: &mut usize, bytes: &mut u64) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                rec(&e.path(), files, bytes);
            } else if md.is_file() {
                *files += 1;
                *bytes += md.len();
            }
        }
    }
    let (mut files, mut bytes) = (0, 0);
    if valid_tid(tid) {
        rec(&sdmc_dir(docs, tid).join("switch"), &mut files, &mut bytes);
    }
    (files, bytes)
}

fn is_junk(name: &str) -> bool {
    name == ".DS_Store" || name.starts_with("._") || name == "__MACOSX"
}

fn game_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .map(|e| GAME_EXTS.contains(&e.to_string_lossy().to_lowercase().as_str()))
        .unwrap_or(false)
}

/// A relative path that stays inside its root: no `..`, no absolute head, no empty or `.` part.
fn safe_rel(parts: &[&str]) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for p in parts {
        if p.is_empty() || *p == "." || *p == ".." || p.contains('\0') {
            return None;
        }
        out.push(p);
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

// MARK: - Pairing

/// Where a switch file comes from, in a plan.
#[derive(Clone)]
enum Src {
    File(PathBuf),
    Zip(usize),
    /// A RAR entry, by its name in the archive (extraction walks the archive once).
    Rar(String),
}

struct Planned {
    src: Src,
    /// Under `sdmc/switch/`.
    rel: PathBuf,
    size: u64,
}

/// The inside of one package, read once: its pairs and, per pair, the switch files to land and
/// the game member/file to extract. A zip is opened once and kept for the extraction.
struct Package {
    pairs: Vec<Pair>,
    plans: Vec<Vec<Planned>>,
    /// Per pair: the game source (archive member or file path).
    game_src: Vec<Option<Src>>,
    zip: Option<Zip>,
    /// A RAR package: its path and password, reopened for the extraction walk.
    rar: Option<(PathBuf, Option<String>)>,
    /// Every archive entry (name, size, source), for the extra containers of a directory.
    entries: Vec<(String, u64, Src)>,
    /// A wanted entry (game or switch file) is encrypted.
    encrypted_wanted: bool,
}

fn dir_of(parts: &[&str]) -> String {
    parts[..parts.len().saturating_sub(1)].join("/")
}

/// Pairs an archive's entries by directory, at whatever depth: a game container and the
/// `switch/` tree beside it. `entries` is (name, size, source, encrypted).
fn package_entries(
    entries: Vec<(String, u64, Src, bool)>,
    zip: Option<Zip>,
    rar: Option<(PathBuf, Option<String>)>,
) -> Package {
    let mut dirs: Vec<String> = Vec::new();
    let mut pairs: Vec<Pair> = Vec::new();
    let mut plans: Vec<Vec<Planned>> = Vec::new();
    let mut game_src: Vec<Option<Src>> = Vec::new();
    let mut encrypted_wanted = false;
    let pair_at = |dirs: &mut Vec<String>,
                   pairs: &mut Vec<Pair>,
                   plans: &mut Vec<Vec<Planned>>,
                   game_src: &mut Vec<Option<Src>>,
                   dir: &str|
     -> usize {
        if let Some(i) = dirs.iter().position(|d| d == dir) {
            return i;
        }
        dirs.push(dir.to_string());
        pairs.push(Pair {
            dir: dir.to_string(),
            game: None,
            switch_files: 0,
            switch_bytes: 0,
            game_bytes: 0,
        });
        plans.push(Vec::new());
        game_src.push(None);
        dirs.len() - 1
    };
    let mut kept: Vec<(String, u64, Src)> = Vec::new();
    for (name, size, src, encrypted) in entries {
        if name.ends_with('/') || name.ends_with('\\') {
            continue;
        }
        let norm = name.replace('\\', "/");
        let parts: Vec<&str> = norm.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() || parts.iter().any(|p| is_junk(p)) {
            continue;
        }
        kept.push((norm.clone(), size, src.clone()));
        if let Some(at) = parts.iter().position(|p| p.eq_ignore_ascii_case("switch")) {
            // a switch/ tree: its pair is the directory holding it, at whatever depth
            let rel = &parts[at + 1..];
            if rel.is_empty() {
                continue;
            }
            let Some(rel) = safe_rel(rel) else { continue };
            let dir = parts[..at].join("/");
            let pi = pair_at(&mut dirs, &mut pairs, &mut plans, &mut game_src, &dir);
            pairs[pi].switch_files += 1;
            pairs[pi].switch_bytes += size;
            encrypted_wanted |= encrypted;
            plans[pi].push(Planned { src, rel, size });
        } else if let Some(base) = parts.last().copied() {
            if game_name(base) {
                let dir = dir_of(&parts);
                let pi = pair_at(&mut dirs, &mut pairs, &mut plans, &mut game_src, &dir);
                encrypted_wanted |= encrypted;
                // several containers in one directory (a base game and its update): the pair
                // stands for the first base-looking one; the rest are extracted with it.
                if pairs[pi].game.is_none() {
                    pairs[pi].game = Some(base.to_string());
                    pairs[pi].game_bytes = size;
                    game_src[pi] = Some(src);
                }
            }
        }
    }
    Package {
        pairs,
        plans,
        game_src,
        zip,
        rar,
        entries: kept,
        encrypted_wanted,
    }
}

fn package_zip(path: &Path, password: Option<&str>) -> Result<Package, String> {
    let mut z = Zip::open(path).map_err(|e| e.to_string())?;
    z.set_password(password);
    let entries = z
        .members
        .iter()
        .enumerate()
        .map(|(i, m)| (m.name.clone(), m.size, Src::Zip(i), m.encrypted))
        .collect();
    Ok(package_entries(entries, Some(z), None))
}

/// A RAR package, listed (headers only, streamed): the same pairing as a zip. Encrypted
/// headers need the password even to list; encrypted files with plain headers list fine and
/// ask at extraction (the caller is told early, `encrypted_wanted`).
fn package_rar(path: &Path, password: Option<&str>) -> Result<Package, String> {
    let pw = password.filter(|p| !p.is_empty());
    let archive = match pw {
        Some(pw) => unrar::Archive::with_password(path, pw),
        None => unrar::Archive::new(path),
    };
    let mut open = archive
        .open_for_listing()
        .map_err(|e| rar_error(&e, pw.is_some()))?;
    if open.has_encrypted_headers() && pw.is_none() {
        return Err(crate::zip::PASSWORD_NEEDED.into());
    }
    let mut entries = Vec::new();
    loop {
        match open.read_header() {
            Ok(Some(header)) => {
                let e = header.entry();
                let name = e.filename.to_string_lossy().replace('\\', "/");
                if e.is_file() {
                    entries.push((
                        name.clone(),
                        e.unpacked_size,
                        Src::Rar(name),
                        e.is_encrypted(),
                    ));
                }
                open = header.skip().map_err(|e| rar_error(&e, pw.is_some()))?;
            }
            Ok(None) => break,
            Err(e) => return Err(rar_error(&e, pw.is_some())),
        }
    }
    Ok(package_entries(
        entries,
        None,
        Some((path.to_path_buf(), pw.map(str::to_string))),
    ))
}

/// A RAR failure in the app's terms: the password sentinels, or the library's own words.
fn rar_error(e: &unrar::error::UnrarError, password_given: bool) -> String {
    use unrar::error::Code;
    match e.code {
        Code::MissingPassword => crate::zip::PASSWORD_NEEDED.into(),
        Code::BadPassword => crate::zip::PASSWORD_WRONG.into(),
        // a wrong password on plain-header files often surfaces as a CRC/data failure
        Code::BadData if password_given => crate::zip::PASSWORD_WRONG.into(),
        _ => format!("archive rar illisible : {e}"),
    }
}

fn package_folder(path: &Path) -> Result<Package, String> {
    // A folder picked as the switch folder itself, or one folder of switch/ (`switch/<game>`):
    // a switch-only pair, kept under its own name in the second case.
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let has_switch_child = ["switch", "Switch", "SWITCH"]
        .iter()
        .any(|n| path.join(n).is_dir());
    let mut pkg = Package {
        pairs: Vec::new(),
        plans: Vec::new(),
        game_src: Vec::new(),
        zip: None,
        rar: None,
        entries: Vec::new(),
        encrypted_wanted: false,
    };
    if name.eq_ignore_ascii_case("switch") {
        let mut plan = Vec::new();
        plan_tree(path, Path::new(""), &mut plan);
        pkg.pairs.push(pair_of("", None, &plan, 0));
        pkg.plans.push(plan);
        pkg.game_src.push(None);
        return Ok(pkg);
    }
    if !has_switch_child && (path.join("atmosphere").is_dir() || path.join("Nintendo").is_dir()) {
        return Err(
            "ce dossier est une racine de carte SD sans dossier switch : choisis le dossier switch lui-même"
                .into(),
        );
    }
    // Walk the package: a directory holding a game and/or a switch/ is a pair; the inside of
    // switch/ is data, never searched for games. A lone folder with neither is one folder of
    // switch/ picked directly.
    fn walk(dir: &Path, rel: &str, depth: usize, pkg: &mut Package) {
        if depth > 8 {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        let mut games: Vec<(String, PathBuf, u64)> = Vec::new();
        let mut switch_dir: Option<PathBuf> = None;
        let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
        for e in entries {
            let n = e.file_name().to_string_lossy().into_owned();
            if is_junk(&n) || n.starts_with('.') {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                if e.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                    continue;
                }
                if n.eq_ignore_ascii_case("switch") {
                    switch_dir = Some(e.path());
                } else {
                    subdirs.push((n, e.path()));
                }
            } else if md.is_file() && game_name(&n) {
                games.push((n, e.path(), md.len()));
            }
        }
        if !games.is_empty() || switch_dir.is_some() {
            let mut plan = Vec::new();
            if let Some(sw) = &switch_dir {
                plan_tree(sw, Path::new(""), &mut plan);
            }
            let (game, game_bytes, src) = match games.first() {
                Some((n, p, size)) => (Some(n.clone()), *size, Some(Src::File(p.clone()))),
                None => (None, 0, None),
            };
            pkg.pairs.push(pair_of(rel, game, &plan, game_bytes));
            pkg.plans.push(plan);
            pkg.game_src.push(src);
        }
        for (n, p) in subdirs {
            let child = if rel.is_empty() {
                n
            } else {
                format!("{rel}/{n}")
            };
            walk(&p, &child, depth + 1, pkg);
        }
    }
    walk(path, "", 0, &mut pkg);
    if pkg.pairs.is_empty() {
        if name.is_empty() {
            return Err("dossier illisible".into());
        }
        // one folder of switch/ picked directly: switch/<name>/...
        let mut plan = Vec::new();
        plan_tree(path, Path::new(&name), &mut plan);
        if plan.is_empty() {
            return Err(
                "aucun fichier switch/ trouvé : choisis le dossier switch, le dossier qui le contient, ou l'archive (zip/rar) du portage"
                    .into(),
            );
        }
        pkg.pairs.push(pair_of("", None, &plan, 0));
        pkg.plans.push(plan);
        pkg.game_src.push(None);
    }
    Ok(pkg)
}

fn pair_of(dir: &str, game: Option<String>, plan: &[Planned], game_bytes: u64) -> Pair {
    Pair {
        dir: dir.to_string(),
        game,
        switch_files: plan.len(),
        switch_bytes: plan.iter().map(|p| p.size).sum(),
        game_bytes,
    }
}

/// The files of a switch tree, planned under `rel_root` ("" or the picked folder's name).
fn plan_tree(dir: &Path, rel_root: &Path, plan: &mut Vec<Planned>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let n = e.file_name().to_string_lossy().into_owned();
        if is_junk(&n) {
            continue;
        }
        let Ok(md) = e.metadata() else { continue };
        if md.is_dir() {
            if e.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                continue;
            }
            plan_tree(&e.path(), &rel_root.join(&n), plan);
        } else if md.is_file() {
            plan.push(Planned {
                src: Src::File(e.path()),
                rel: rel_root.join(&n),
                size: md.len(),
            });
        }
    }
}

fn open_package(path: &Path, password: Option<&str>) -> Result<Package, String> {
    let pkg = if path.is_dir() {
        package_folder(path)?
    } else if path.is_file() {
        // by magic, not extension: a portage arrives as .zip, .rar, or renamed either way
        let mut head = [0u8; 8];
        let n = fs::File::open(path)
            .and_then(|mut f| f.read(&mut head))
            .unwrap_or(0);
        if n >= 7 && &head[..7] == b"Rar!\x1a\x07\x00"
            || n >= 8 && &head[..8] == b"Rar!\x1a\x07\x01\x00"
        {
            package_rar(path, password)?
        } else {
            package_zip(path, password)?
        }
    } else {
        return Err(format!("{} : introuvable", path.display()));
    };
    // said before any byte is written, so the app can ask for the password and retry whole
    if pkg.encrypted_wanted && password.filter(|p| !p.is_empty()).is_none() {
        return Err(crate::zip::PASSWORD_NEEDED.into());
    }
    Ok(pkg)
}

/// The pairs of a package (zip, rar or folder), in directory order. Empty when it holds
/// neither a game nor a `switch/` tree.
pub fn pairs(path: &Path, password: Option<&str>) -> Result<Vec<Pair>, String> {
    Ok(open_package(path, password)?.pairs)
}

// MARK: - Space, checked before the first byte

fn human(bytes: u64) -> String {
    const GB: f64 = 1_000_000_000.0;
    const MB: f64 = 1_000_000.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.0} MB", b / MB)
    } else {
        format!("{bytes} B")
    }
}

/// The free space a plan needs at its peak: the final growth plus the largest `.part` that
/// coexists with the file it replaces. `dest_root` is where the files land.
fn plan_needed(plan: &[Planned], dest_root: &Path) -> u64 {
    // files land one at a time through a `.part`: at file i the free space holds the growth
    // of the files before it plus its own part, beside the file it replaces
    let mut growth: i128 = 0;
    let mut peak: i128 = 0;
    for p in plan {
        let old = fs::metadata(dest_root.join(&p.rel))
            .map(|m| m.len())
            .unwrap_or(0);
        peak = peak.max(growth + p.size as i128);
        growth += p.size as i128 - old as i128;
    }
    peak.max(growth).max(0) as u64
}

fn check_space(needed: u64, free: Option<u64>) -> Result<(), String> {
    if let Some(free) = free {
        if free < needed {
            return Err(format!(
                "空间不足：需要约 {} 可用空间，还差 {}（当前可用 {}）。清理空间后再导入，本次未写入任何文件。",
                human(needed),
                human(needed - free),
                human(free)
            ));
        }
    }
    Ok(())
}

/// The space importing pair `index` needs (its game into `games/`, its switch tree into this
/// game's SD card; `tid` empty counts the switch tree gross). What the caller checks against
/// the free space before anything is written.
pub fn needed(
    docs: &Path,
    tid: &str,
    path: &Path,
    index: usize,
    password: Option<&str>,
) -> Result<u64, String> {
    let pkg = open_package(path, password)?;
    let pair = pkg
        .pairs
        .get(index)
        .ok_or_else(|| "paire introuvable dans le paquet".to_string())?;
    let mut total = 0u64;
    if let Some(game) = &pair.game {
        let dest = docs.join("games").join(game);
        let same =
            dest.is_file() && fs::metadata(&dest).map(|m| m.len()).ok() == Some(pair.game_bytes);
        if !same {
            total += pair.game_bytes;
        }
    }
    let root = if valid_tid(tid) {
        sdmc_dir(docs, tid).join("switch")
    } else {
        PathBuf::from("/nonexistent-switch-root")
    };
    total += plan_needed(&pkg.plans[index], &root);
    Ok(total)
}

// MARK: - Landing files, streamed, with progress

/// A writer that counts and reports: progress in bytes landed, of `total`.
struct Counting<'a> {
    inner: fs::File,
    done: &'a mut u64,
    total: u64,
    progress: &'a mut dyn FnMut(u64, u64),
}

impl Write for Counting<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        *self.done += n as u64;
        (self.progress)(*self.done, self.total);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn part_of(dest: &Path) -> PathBuf {
    dest.with_extension(format!(
        "{}.part",
        dest.extension()
            .map(|e| e.to_string_lossy())
            .unwrap_or_default()
    ))
}

/// Streams `src` over `dest` through a `.part` beside it (a killed or failed import never
/// leaves a truncated file, nor the `.part`, where the game reads). Returns the byte count.
fn place_stream(
    src: &Path,
    dest: &Path,
    done: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{} : {e}", parent.display()))?;
    }
    let part = part_of(dest);
    let landed = (|| -> Result<u64, String> {
        let mut input = fs::File::open(src).map_err(|e| format!("{} : {e}", src.display()))?;
        let out = fs::File::create(&part).map_err(|e| format!("{} : {e}", part.display()))?;
        let mut counting = Counting {
            inner: out,
            done,
            total,
            progress,
        };
        let mut buf = vec![0u8; 1024 * 1024];
        let mut n_total = 0u64;
        loop {
            let n = input
                .read(&mut buf)
                .map_err(|e| format!("{} : {e}", src.display()))?;
            if n == 0 {
                break;
            }
            counting
                .write_all(&buf[..n])
                .map_err(|e| format!("{} : {e}", part.display()))?;
            n_total += n as u64;
        }
        counting
            .flush()
            .map_err(|e| format!("{} : {e}", part.display()))?;
        Ok(n_total)
    })();
    match landed {
        Ok(n) => {
            fs::rename(&part, dest).map_err(|e| {
                let _ = fs::remove_file(&part);
                format!("{} : {e}", dest.display())
            })?;
            Ok(n)
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

/// Extracts zip member `i` over `dest`, streamed, the same `.part` discipline.
fn place_zip(
    z: &mut Zip,
    i: usize,
    dest: &Path,
    done: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{} : {e}", parent.display()))?;
    }
    let part = part_of(dest);
    let landed = (|| -> Result<u64, String> {
        let out = fs::File::create(&part).map_err(|e| format!("{} : {e}", part.display()))?;
        let mut counting = Counting {
            inner: out,
            done,
            total,
            progress,
        };
        let n = z.extract(i, &mut counting).map_err(|e| e.to_string())?;
        counting
            .flush()
            .map_err(|e| format!("{} : {e}", part.display()))?;
        Ok(n)
    })();
    match landed {
        Ok(n) => {
            fs::rename(&part, dest).map_err(|e| {
                let _ = fs::remove_file(&part);
                format!("{} : {e}", dest.display())
            })?;
            Ok(n)
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

/// One file to land: its source, destination and size.
struct Job {
    src: Src,
    dest: PathBuf,
    size: u64,
}

/// Lands every job, streamed, reporting bytes of `total`. RAR jobs go in one walk of the
/// archive (it is sequential, and solid archives need it); the rest one by one. Returns the
/// bytes written per job, in job order.
fn run_jobs(
    pkg: &mut Package,
    jobs: &[Job],
    done: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Vec<u64>, String> {
    let mut written = vec![0u64; jobs.len()];
    let rar_jobs: Vec<usize> = jobs
        .iter()
        .enumerate()
        .filter(|(_, j)| matches!(j.src, Src::Rar(_)))
        .map(|(i, _)| i)
        .collect();
    if !rar_jobs.is_empty() {
        let (path, password) = pkg
            .rar
            .clone()
            .ok_or_else(|| "source illisible dans le paquet".to_string())?;
        let wanted: Vec<(String, PathBuf, u64)> = rar_jobs
            .iter()
            .map(|&i| match &jobs[i].src {
                Src::Rar(name) => (name.clone(), jobs[i].dest.clone(), jobs[i].size),
                _ => unreachable!(),
            })
            .collect();
        let landed = rar_extract(&path, password.as_deref(), &wanted, done, total, progress)?;
        for (k, &i) in rar_jobs.iter().enumerate() {
            written[i] = landed[k];
        }
    }
    for (i, job) in jobs.iter().enumerate() {
        match (&job.src, &mut pkg.zip) {
            (Src::Rar(_), _) => {}
            (Src::Zip(member), Some(z)) => {
                written[i] = place_zip(z, *member, &job.dest, done, total, progress)?;
            }
            (Src::File(src), _) => {
                written[i] = place_stream(src, &job.dest, done, total, progress)?;
            }
            _ => return Err("source illisible dans le paquet".into()),
        }
    }
    Ok(written)
}

/// Extracts the wanted RAR entries in one sequential walk, each through a `.part` beside its
/// destination. The library gives no byte callback, so progress polls the `.part` being
/// written while the walk runs on its own thread.
fn rar_extract(
    path: &Path,
    password: Option<&str>,
    wanted: &[(String, PathBuf, u64)],
    done: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Vec<u64>, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    for (_, dest, _) in wanted {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{} : {e}", parent.display()))?;
        }
    }
    let completed = Arc::new(AtomicU64::new(0));
    let current: Arc<Mutex<Option<(PathBuf, u64)>>> = Arc::new(Mutex::new(None));
    let (tx, rx) = mpsc::channel::<Result<Vec<u64>, String>>();
    let base = *done;
    let result = std::thread::scope(|scope| {
        let completed_w = completed.clone();
        let current_w = current.clone();
        scope.spawn(move || {
            let _ = tx.send((|| -> Result<Vec<u64>, String> {
                let pw = password.filter(|p| !p.is_empty());
                let archive = match pw {
                    Some(pw) => unrar::Archive::with_password(path, pw),
                    None => unrar::Archive::new(path),
                };
                let mut open = archive
                    .open_for_processing()
                    .map_err(|e| rar_error(&e, pw.is_some()))?;
                let mut landed = vec![0u64; wanted.len()];
                let mut left: Vec<usize> = (0..wanted.len()).collect();
                loop {
                    let header = match open.read_header() {
                        Ok(Some(h)) => h,
                        Ok(None) => break,
                        Err(e) => return Err(rar_error(&e, pw.is_some())),
                    };
                    let name = header.entry().filename.to_string_lossy().replace('\\', "/");
                    let at = left.iter().position(|&i| wanted[i].0 == name);
                    match at {
                        Some(k) => {
                            let i = left.remove(k);
                            let dest = &wanted[i].1;
                            let part = part_of(dest);
                            *current_w.lock().unwrap() = Some((part.clone(), wanted[i].2));
                            let step = header
                                .extract_to(&part)
                                .map_err(|e| rar_error(&e, pw.is_some()));
                            *current_w.lock().unwrap() = None;
                            match step {
                                Ok(next) => {
                                    open = next;
                                    fs::rename(&part, dest).map_err(|e| {
                                        let _ = fs::remove_file(&part);
                                        format!("{} : {e}", dest.display())
                                    })?;
                                    landed[i] = wanted[i].2;
                                    completed_w.fetch_add(wanted[i].2, Ordering::Relaxed);
                                }
                                Err(e) => {
                                    let _ = fs::remove_file(&part);
                                    return Err(e);
                                }
                            }
                        }
                        None => {
                            open = header.skip().map_err(|e| rar_error(&e, pw.is_some()))?;
                        }
                    }
                }
                if !left.is_empty() {
                    return Err(format!(
                        "{} : introuvable dans l'archive rar",
                        wanted[left[0]].0
                    ));
                }
                Ok(landed)
            })());
        });
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(150)) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let mut at = base + completed.load(Ordering::Relaxed);
                    if let Some((part, size)) = current.lock().unwrap().clone() {
                        let n = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                        at += n.min(size);
                    }
                    progress(at.min(total), total);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err("extraction rar interrompue".into())
                }
            }
        }
    });
    let landed = result?;
    *done = base + landed.iter().sum::<u64>();
    progress((*done).min(total), total);
    Ok(landed)
}

// MARK: - The two halves of a pair

/// Puts pair `index`'s game container(s) into `Documents/games/`, where the library scans
/// them, and returns their file names. A file already there at the same size is left alone.
/// The space is checked before the first byte; `free` is the caller's free-space reading.
pub fn extract_game(
    docs: &Path,
    path: &Path,
    index: usize,
    free: Option<u64>,
    password: Option<&str>,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Vec<String>, String> {
    let mut pkg = open_package(path, password)?;
    let pair = pkg
        .pairs
        .get(index)
        .cloned()
        .ok_or_else(|| "paire introuvable dans le paquet".to_string())?;
    let games_dir = docs.join("games");
    fs::create_dir_all(&games_dir).map_err(|e| format!("{} : {e}", games_dir.display()))?;

    // every container of the pair's directory (base game, update, DLC), by source
    let mut jobs: Vec<(Src, String, u64)> = Vec::new();
    if pkg.zip.is_some() || pkg.rar.is_some() {
        for (name, size, src) in &pkg.entries {
            let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty()).collect();
            if parts
                .iter()
                .any(|p| is_junk(p) || p.eq_ignore_ascii_case("switch"))
            {
                continue;
            }
            if let Some(base) = parts.last().copied() {
                if game_name(base) && dir_of(&parts) == pair.dir {
                    jobs.push((src.clone(), base.to_string(), *size));
                }
            }
        }
    } else if let (Some(src), Some(name)) = (&pkg.game_src[index], &pair.game) {
        // a folder pair: the containers beside the switch/ (the first was planned; its
        // siblings in the same directory travel too)
        let dir = match src {
            Src::File(p) => p.parent().map(|d| d.to_path_buf()),
            _ => None,
        };
        if let Some(dir) = dir {
            if let Ok(rd) = fs::read_dir(&dir) {
                let mut names: Vec<_> = rd.flatten().collect();
                names.sort_by_key(|e| e.file_name());
                for e in names {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if game_name(&n) && e.metadata().map(|m| m.is_file()).unwrap_or(false) {
                        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                        jobs.push((Src::File(e.path()), n, size));
                    }
                }
            }
        }
        if jobs.is_empty() {
            jobs.push((Src::File(PathBuf::new()), name.clone(), pair.game_bytes));
        }
    }
    let total: u64 = jobs
        .iter()
        .filter(|(_, name, size)| {
            let dest = games_dir.join(name);
            !(dest.is_file() && fs::metadata(&dest).map(|m| m.len()).ok() == Some(*size))
        })
        .map(|(_, _, size)| *size)
        .sum();
    check_space(total, free)?;
    let mut done = 0u64;
    let mut out = Vec::new();
    let mut landing: Vec<Job> = Vec::new();
    for (src, name, size) in jobs {
        let dest = games_dir.join(&name);
        let same = dest.is_file() && fs::metadata(&dest).map(|m| m.len()).ok() == Some(size);
        if !same {
            landing.push(Job { src, dest, size });
        }
        out.push(name);
    }
    run_jobs(&mut pkg, &landing, &mut done, total, progress)?;
    progress(total, total);
    Ok(out)
}

/// Imports pair `index`'s `switch/` tree into this game's SD card (`index` of `usize::MAX`
/// imports every pair's tree, for a folder/zip picked on the game page). The space is checked
/// before the first byte; progress is bytes landed of the switch total.
pub fn import_switch(
    docs: &Path,
    tid: &str,
    path: &Path,
    index: usize,
    free: Option<u64>,
    password: Option<&str>,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Report, String> {
    if !valid_tid(tid) {
        return Err("identifiant du titre illisible".into());
    }
    let mut pkg = open_package(path, password)?;
    let root = sdmc_dir(docs, tid).join("switch");
    let chosen: Vec<usize> = if index == usize::MAX {
        (0..pkg.pairs.len()).collect()
    } else if index < pkg.pairs.len() {
        vec![index]
    } else {
        return Err("paire introuvable dans le paquet".into());
    };
    let mut report = Report {
        games: chosen
            .iter()
            .filter_map(|&i| pkg.pairs[i].game.clone())
            .collect(),
        ..Default::default()
    };
    let total: u64 = chosen.iter().map(|&i| pkg.pairs[i].switch_bytes).sum();
    if total == 0 {
        return Err(
            "aucun fichier switch/ trouvé : choisis le dossier switch, le dossier qui le contient, ou l'archive (zip/rar) du portage"
                .into(),
        );
    }
    let needed: u64 = chosen
        .iter()
        .map(|&i| plan_needed(&pkg.plans[i], &root))
        .sum();
    check_space(needed, free)?;
    let mut done = 0u64;
    let mut landing: Vec<Job> = Vec::new();
    for &i in &chosen {
        for p in &pkg.plans[i] {
            landing.push(Job {
                src: p.src.clone(),
                dest: root.join(&p.rel),
                size: p.size,
            });
        }
    }
    let written = run_jobs(&mut pkg, &landing, &mut done, total, progress)?;
    report.bytes = written.iter().sum();
    report.files = written.len();
    progress(total, total);
    Ok(report)
}
