//! Mods and cheats, for the game sheet: `ibuilder-mods`' app side (list, switch, delete, import a .zip or a folder) behind five entry points. Nothing here applies a mod:
//! exefs patches are applied by stage 2 of the chain, RomFS files and cheats at each boot, both reading the store these calls write
//! (`Documents/games/<title id>/mods/<mod>/...` and `mods.tsv`).
//!
//! * [`ibuilder_mods_list`]          `mod TAB name TAB on TAB romfs files TAB code patch files TAB cheat files TAB bytes LF`, each followed by its
//!   `patch TAB mod TAB block TAB on LF` and `cheat TAB mod TAB section TAB on LF` rows. Returns the length the whole text needs.
//! * [`ibuilder_mods_set`]           `kind` is `mod`, `patch` or `cheat`; `name` is the block or section (NULL for a mod).
//! * [`ibuilder_mods_delete`]        the mod's files and its rows of `mods.tsv`.
//! * [`ibuilder_mods_import`]        a .zip file or a folder: 0 and `mod TAB name` / `kept TAB n` / `note TAB text` lines in `report`, or `IBUILDER_E_IO` and the reason.
//! * [`ibuilder_mods_rebuild_needed`] 1 when the enabled mods' code patches differ from what the last build applied (`mods.applied`), else 0.

use std::os::raw::{c_char, c_int};
use std::path::Path;

use super::{cstr, fill, guard, set_error, E_BAD_ARG, E_IO, E_PANIC};

fn valid_tid(t: &str) -> bool {
    t.len() == 16 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

/// # Safety
/// `docs` and `title_id` are NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_list(
    docs: *const c_char,
    title_id: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(docs) }, unsafe { cstr(title_id) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) || !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        let text = ibuilder_mods::manage::list_tsv(Path::new(&docs), &tid);
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &text) }
    })
}

/// # Safety
/// Every string is NUL-terminated (`name` may be NULL).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_set(
    docs: *const c_char,
    title_id: *const c_char,
    kind: *const c_char,
    module: *const c_char,
    name: *const c_char,
    on: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid), Some(kind), Some(module)) = (
            unsafe { cstr(docs) },
            unsafe { cstr(title_id) },
            unsafe { cstr(kind) },
            unsafe { cstr(module) },
        ) else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let name = unsafe { cstr(name) };
        if !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        match ibuilder_mods::manage::set(
            Path::new(&docs),
            &tid,
            &kind,
            &module,
            name.as_deref(),
            on != 0,
        ) {
            Ok(()) => 0,
            Err(e) => {
                set_error(format!("mods : {e}"));
                E_IO
            }
        }
    })
}

/// # Safety
/// Every string is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_delete(
    docs: *const c_char,
    title_id: *const c_char,
    module: *const c_char,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid), Some(module)) =
            (unsafe { cstr(docs) }, unsafe { cstr(title_id) }, unsafe {
                cstr(module)
            })
        else {
            return E_BAD_ARG;
        };
        if !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        match ibuilder_mods::manage::delete(Path::new(&docs), &tid, &module) {
            Ok(()) => 0,
            Err(e) => {
                set_error(format!("mods : {e}"));
                E_IO
            }
        }
    })
}

/// # Safety
/// `docs`, `title_id` and `path` are NUL-terminated; `report` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_import(
    docs: *const c_char,
    title_id: *const c_char,
    path: *const c_char,
    report: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid), Some(path)) =
            (unsafe { cstr(docs) }, unsafe { cstr(title_id) }, unsafe {
                cstr(path)
            })
        else {
            return E_BAD_ARG;
        };
        if cap < 0 || (report.is_null() && cap > 0) || !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        match ibuilder_mods::manage::import_path(Path::new(&docs), &tid, Path::new(&path)) {
            Ok(r) => {
                let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
                let mut text = String::new();
                for m in &r.mods {
                    text.push_str(&format!("mod\t{}\n", clean(m)));
                }
                text.push_str(&format!("kept\t{}\n", r.kept));
                for n in &r.notes {
                    text.push_str(&format!("note\t{}\n", clean(n)));
                }
                // SAFETY: `report` is valid for `cap` bytes by contract.
                unsafe { fill(report, cap, &text) };
                0
            }
            Err(e) => {
                set_error(format!("mods : {e}"));
                // SAFETY: as above.
                unsafe { fill(report, cap, &e) };
                E_IO
            }
        }
    })
}

/// # Safety
/// `docs` and `title_id` are NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_rebuild_needed(
    docs: *const c_char,
    title_id: *const c_char,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(docs) }, unsafe { cstr(title_id) }) else {
            return E_BAD_ARG;
        };
        if !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        ibuilder_mods::manage::rebuild_needed(Path::new(&docs), &tid) as c_int
    })
}

/// Returns newline-separated uppercase NSO BuildIDs recorded for `title_id` (`build_ids.txt`).
///
/// # Safety
/// `docs` and `title_id` are NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_mods_build_ids(
    docs: *const c_char,
    title_id: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(docs) }, unsafe { cstr(title_id) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) || !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        let ids = ibuilder_mods::manage::build_ids(Path::new(&docs), &tid).join("\n");
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &ids) }
    })
}

/// The SD card of a homebrew port (`ibuilder-mods` `sdmc`): the `switch/` folder a small NSP
/// reads as `sdmc:/switch/...`, stored in `<docs>/games/<title id>/sdmc/switch/` where the
/// chain's `DM_SDCARD` points the engine. A package (zip or folder, several GiB, ZIP64 read)
/// pairs every game container with the `switch/` folder in the same directory, at any depth.
///
/// The progress callback is called with bytes landed and the total, from the calling thread;
/// `free_bytes` is the caller's free-space reading (-1: unknown), checked before the first
/// byte is written. `index` names a pair of `ibuilder_sdmc_pairs` (-1: every pair's switch
/// tree, for `ibuilder_sdmc_import` only).
type SdmcProgress = Option<unsafe extern "C" fn(u64, u64, *mut std::os::raw::c_void)>;

fn sdmc_progress<'a>(
    cb: SdmcProgress,
    ctx: *mut std::os::raw::c_void,
) -> impl FnMut(u64, u64) + 'a {
    // SAFETY: the caller keeps `ctx` valid for the call; the callback runs on this thread.
    move |done, total| {
        if let Some(cb) = cb {
            unsafe { cb(done, total, ctx) };
        }
    }
}

fn sdmc_report(r: &ibuilder_mods::sdmc::Report) -> String {
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let mut text = format!("files\t{}\nbytes\t{}\n", r.files, r.bytes);
    for g in &r.games {
        text.push_str(&format!("game\t{}\n", clean(g)));
    }
    for n in &r.notes {
        text.push_str(&format!("note\t{}\n", clean(n)));
    }
    text
}

/// The pairs of a package, one line each:
/// `pair TAB index TAB dir TAB game name (empty: none) TAB switch files TAB switch bytes TAB game bytes`.
///
/// # Safety
/// `path` and `password` (empty: none) are NUL-terminated; `report` is NULL or valid for
/// `cap` bytes. An encrypted package without (or with a wrong) password fails with the
/// `sdmc-password-needed` / `sdmc-password-wrong` sentinel in `report`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sdmc_pairs(
    path: *const c_char,
    password: *const c_char,
    report: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(path), Some(password)) = (unsafe { cstr(path) }, unsafe { cstr(password) })
        else {
            return E_BAD_ARG;
        };
        if cap < 0 || (report.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        match ibuilder_mods::sdmc::pairs(Path::new(&path), Some(&password)) {
            Ok(pairs) => {
                let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
                let text: String = pairs
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        format!(
                            "pair\t{i}\t{}\t{}\t{}\t{}\t{}\n",
                            clean(&p.dir),
                            clean(p.game.as_deref().unwrap_or("")),
                            p.switch_files,
                            p.switch_bytes,
                            p.game_bytes
                        )
                    })
                    .collect();
                // SAFETY: `report` is valid for `cap` bytes by contract.
                unsafe { fill(report, cap, &text) };
                0
            }
            Err(e) => {
                set_error(format!("sdmc : {e}"));
                // SAFETY: as above.
                unsafe { fill(report, cap, &e) };
                E_IO
            }
        }
    })
}

/// The free space importing pair `index` needs at its peak, as decimal text in `buf`
/// (`title_id` may be empty: the switch tree then counts gross). Returns the length the whole
/// text needs, or `IBUILDER_E_IO` with the reason in `buf`.
///
/// # Safety
/// `docs`, `title_id` and `path` are NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sdmc_needed(
    docs: *const c_char,
    title_id: *const c_char,
    path: *const c_char,
    index: c_int,
    password: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid), Some(path), Some(password)) = (
            unsafe { cstr(docs) },
            unsafe { cstr(title_id) },
            unsafe { cstr(path) },
            unsafe { cstr(password) },
        ) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) || index < 0 {
            return E_BAD_ARG;
        }
        match ibuilder_mods::sdmc::needed(
            Path::new(&docs),
            &tid,
            Path::new(&path),
            index as usize,
            Some(&password),
        ) {
            // SAFETY: `buf` is valid for `cap` bytes by contract.
            Ok(n) => unsafe { fill(buf, cap, &n.to_string()) },
            Err(e) => {
                set_error(format!("sdmc : {e}"));
                // SAFETY: as above.
                unsafe { fill(buf, cap, &e) };
                E_IO
            }
        }
    })
}

/// Imports pair `index`'s `switch/` tree for this game (-1: every pair's). 0 and the report
/// lines, or `IBUILDER_E_IO` and the reason (in Chinese when the space is short: what is
/// needed, what is missing, and that nothing was written).
///
/// # Safety
/// `docs`, `title_id` and `path` are NUL-terminated; `report` is NULL or valid for `cap`
/// bytes; `progress`/`ctx` follow the type's contract above.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sdmc_import(
    docs: *const c_char,
    title_id: *const c_char,
    path: *const c_char,
    index: c_int,
    free_bytes: i64,
    password: *const c_char,
    progress: SdmcProgress,
    ctx: *mut std::os::raw::c_void,
    report: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid), Some(path), Some(password)) = (
            unsafe { cstr(docs) },
            unsafe { cstr(title_id) },
            unsafe { cstr(path) },
            unsafe { cstr(password) },
        ) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (report.is_null() && cap > 0) || !valid_tid(&tid) || index < -1 {
            return E_BAD_ARG;
        }
        let index = if index < 0 {
            usize::MAX
        } else {
            index as usize
        };
        let free = u64::try_from(free_bytes).ok();
        let mut on_progress = sdmc_progress(progress, ctx);
        match ibuilder_mods::sdmc::import_switch(
            Path::new(&docs),
            &tid,
            Path::new(&path),
            index,
            free,
            Some(&password),
            &mut on_progress,
        ) {
            Ok(r) => {
                // SAFETY: `report` is valid for `cap` bytes by contract.
                unsafe { fill(report, cap, &sdmc_report(&r)) };
                0
            }
            Err(e) => {
                set_error(format!("sdmc : {e}"));
                // SAFETY: as above.
                unsafe { fill(report, cap, &e) };
                E_IO
            }
        }
    })
}

/// Puts pair `index`'s game container(s) into `<docs>/games/`; the report lists one
/// `game TAB name` line each. The caller reads the title id from the landed file, then calls
/// `ibuilder_sdmc_import` for the same pair.
///
/// # Safety
/// `docs` and `path` are NUL-terminated; `report` is NULL or valid for `cap` bytes;
/// `progress`/`ctx` follow the type's contract above.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sdmc_extract_game(
    docs: *const c_char,
    path: *const c_char,
    index: c_int,
    free_bytes: i64,
    password: *const c_char,
    progress: SdmcProgress,
    ctx: *mut std::os::raw::c_void,
    report: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(path), Some(password)) =
            (unsafe { cstr(docs) }, unsafe { cstr(path) }, unsafe {
                cstr(password)
            })
        else {
            return E_BAD_ARG;
        };
        if cap < 0 || (report.is_null() && cap > 0) || index < 0 {
            return E_BAD_ARG;
        }
        let free = u64::try_from(free_bytes).ok();
        let mut on_progress = sdmc_progress(progress, ctx);
        match ibuilder_mods::sdmc::extract_game(
            Path::new(&docs),
            Path::new(&path),
            index as usize,
            free,
            Some(&password),
            &mut on_progress,
        ) {
            Ok(games) => {
                let text: String = games
                    .iter()
                    .map(|g| format!("game\t{}\n", g.replace(['\t', '\n', '\r'], " ")))
                    .collect();
                // SAFETY: `report` is valid for `cap` bytes by contract.
                unsafe { fill(report, cap, &text) };
                0
            }
            Err(e) => {
                set_error(format!("sdmc : {e}"));
                // SAFETY: as above.
                unsafe { fill(report, cap, &e) };
                E_IO
            }
        }
    })
}

/// `files TAB bytes` of this game's `sdmc/switch/` (0 and 0 when it has none). Returns the
/// length the whole text needs.
///
/// # Safety
/// `docs` and `title_id` are NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sdmc_summary(
    docs: *const c_char,
    title_id: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(docs) }, unsafe { cstr(title_id) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) || !valid_tid(&tid) {
            return E_BAD_ARG;
        }
        let (files, bytes) = ibuilder_mods::sdmc::summary(Path::new(&docs), &tid);
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &format!("{files}\t{bytes}")) }
    })
}
