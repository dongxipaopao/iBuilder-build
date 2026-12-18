//! The SD card of a homebrew port (`ibuilder_mods::sdmc`): a `switch/` folder or a whole-package
//! zip lands in `Documents/games/<tid>/sdmc/switch/`, where `DM_SDCARD` points the engine.

use flate2::{write::DeflateEncoder, Compression};
use ibuilder_mods::sdmc;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const TID: &str = "0100ABCDEF012000";

struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "mods-sdmc-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn docs(&self) -> PathBuf {
        self.0.join("Documents")
    }
    fn put(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, bytes).unwrap();
        p
    }
    fn landed(&self, rel: &str) -> Vec<u8> {
        fs::read(sdmc::sdmc_dir(&self.docs(), TID).join(rel)).unwrap()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A stored/deflate zip writer, the same shape as manage_spec's.
fn make_zip(path: &Path, members: &[(&str, &[u8], bool)]) {
    let mut out: Vec<u8> = Vec::new();
    let mut cd: Vec<u8> = Vec::new();
    for (name, data, deflate) in members {
        let crc = crc32fast::hash(data);
        let packed = if *deflate {
            let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        } else {
            data.to_vec()
        };
        let method: u16 = if *deflate { 8 } else { 0 };
        let off = out.len() as u32;
        out.extend_from_slice(&[0x50, 0x4b, 3, 4, 20, 0, 0, 0]);
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&packed);
        cd.extend_from_slice(&[0x50, 0x4b, 1, 2, 20, 0, 20, 0, 0, 0]);
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&[0, 0, 0, 0]);
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&[0; 12]);
        cd.extend_from_slice(&off.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_off = out.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&[0x50, 0x4b, 5, 6, 0, 0, 0, 0]);
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    fs::write(path, out).unwrap();
}

#[test]
fn the_switch_folder_itself_lands_under_sdmc() {
    let t = Tmp::new();
    t.put("pkg/switch/spiderman/data.bin", b"DATA");
    t.put("pkg/switch/spiderman/config.ini", b"[x]");
    let r = sdmc::import_switch(
        &t.docs(),
        TID,
        &t.0.join("pkg/switch"),
        usize::MAX,
        None,
        None,
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(r.files, 2);
    assert_eq!(t.landed("switch/spiderman/data.bin"), b"DATA");
    assert_eq!(sdmc::summary(&t.docs(), TID), (2, 7));
}

#[test]
fn a_package_folder_holding_switch_and_the_nsp() {
    let t = Tmp::new();
    t.put("pkg/Game [0100ABCDEF012000].nsp", b"NSP!");
    t.put("pkg/switch/game/a.bin", b"A");
    let games =
        sdmc::extract_game(&t.docs(), &t.0.join("pkg"), 0, None, None, &mut |_, _| {}).unwrap();
    assert_eq!(games, ["Game [0100ABCDEF012000].nsp"]);
    assert_eq!(
        fs::read(t.docs().join("games/Game [0100ABCDEF012000].nsp")).unwrap(),
        b"NSP!"
    );
    let r = sdmc::import_switch(
        &t.docs(),
        TID,
        &t.0.join("pkg"),
        0,
        None,
        None,
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(r.files, 1);
    assert_eq!(r.games, games);
    assert_eq!(t.landed("switch/game/a.bin"), b"A");
}

#[test]
fn one_folder_of_switch_keeps_its_name() {
    let t = Tmp::new();
    t.put("spiderman/data.bin", b"DATA");
    let r = sdmc::import_switch(
        &t.docs(),
        TID,
        &t.0.join("spiderman"),
        usize::MAX,
        None,
        None,
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(r.files, 1);
    assert_eq!(t.landed("switch/spiderman/data.bin"), b"DATA");
}

#[test]
fn a_whole_package_zip() {
    let t = Tmp::new();
    let zip = t.0.join("port.zip");
    make_zip(
        &zip,
        &[
            ("SpiderMan [0100ABCDEF012000].nsp", b"NSP!", false),
            ("switch/spiderman/data.bin", b"DATA", true),
            ("switch/spiderman/sub/b.bin", b"B", false),
            ("readme.txt", b"hi", false),
            ("__MACOSX/switch/._junk", b"j", false),
        ],
    );
    let games = sdmc::extract_game(&t.docs(), &zip, 0, None, None, &mut |_, _| {}).unwrap();
    assert_eq!(games, ["SpiderMan [0100ABCDEF012000].nsp"]);
    let r = sdmc::import_switch(&t.docs(), TID, &zip, 0, None, None, &mut |_, _| {}).unwrap();
    assert_eq!(r.files, 2);
    assert_eq!(t.landed("switch/spiderman/data.bin"), b"DATA");
    assert_eq!(t.landed("switch/spiderman/sub/b.bin"), b"B");
}

#[test]
fn a_zip_under_one_package_folder_and_a_traversal_entry() {
    let t = Tmp::new();
    let zip = t.0.join("port.zip");
    make_zip(
        &zip,
        &[
            ("Port/switch/game/a.bin", b"A", false),
            ("switch/../evil.bin", b"X", false),
        ],
    );
    let r = sdmc::import_switch(&t.docs(), TID, &zip, 0, None, None, &mut |_, _| {}).unwrap();
    assert_eq!(r.files, 1);
    assert_eq!(t.landed("switch/game/a.bin"), b"A");
    assert!(!sdmc::sdmc_dir(&t.docs(), TID).join("evil.bin").exists());
    assert!(!t.docs().join("games").join(TID).join("evil.bin").exists());
}

#[test]
fn reimport_overwrites_same_names_and_keeps_the_rest() {
    let t = Tmp::new();
    t.put("switch/game/data.bin", b"V1");
    sdmc::import_switch(
        &t.docs(),
        TID,
        &t.0.join("switch"),
        usize::MAX,
        None,
        None,
        &mut |_, _| {},
    )
    .unwrap();
    // the game wrote a save into its switch folder; a newer package replaces the data only
    let save = sdmc::sdmc_dir(&t.docs(), TID).join("switch/game/save.dat");
    fs::write(&save, b"SAVE").unwrap();
    t.put("switch/game/data.bin", b"V2-longer");
    sdmc::import_switch(
        &t.docs(),
        TID,
        &t.0.join("switch"),
        usize::MAX,
        None,
        None,
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(t.landed("switch/game/data.bin"), b"V2-longer");
    assert_eq!(fs::read(&save).unwrap(), b"SAVE");
}

#[test]
fn no_switch_anywhere_is_said() {
    let t = Tmp::new();
    t.put("pkg/readme.txt", b"hi");
    let zip = t.0.join("x.zip");
    make_zip(&zip, &[("readme.txt", b"hi", false)]);
    assert!(sdmc::import_switch(&t.docs(), TID, &zip, 0, None, None, &mut |_, _| {}).is_err());
    assert!(sdmc::import_switch(
        &t.docs(),
        "nope",
        &t.0.join("pkg"),
        usize::MAX,
        None,
        None,
        &mut |_, _| {}
    )
    .is_err());
    t.put("sd/atmosphere/contents/x", b"x");
    assert!(sdmc::import_switch(
        &t.docs(),
        TID,
        &t.0.join("sd"),
        usize::MAX,
        None,
        None,
        &mut |_, _| {}
    )
    .is_err());
}

#[test]
fn pairs_are_by_directory_at_any_depth() {
    let t = Tmp::new();
    let zip = t.0.join("ports.zip");
    make_zip(
        &zip,
        &[
            ("a/b/Game One [0100ABCDEF012000].nsp", b"ONE", false),
            ("a/b/switch/one/data.bin", b"1", false),
            ("x/Game Two [0100ABCDEF013000].nsp", b"TWO!", false),
            ("x/switch/two/data.bin", b"22", false),
            ("lonely/Game Three.nsp", b"THREE", false),
            ("orphan/switch/three/data.bin", b"333", false),
        ],
    );
    let pairs = sdmc::pairs(&zip, None).unwrap();
    assert_eq!(pairs.len(), 4);
    let by_dir = |d: &str| pairs.iter().find(|p| p.dir == d).unwrap();
    assert_eq!(
        by_dir("a/b").game.as_deref(),
        Some("Game One [0100ABCDEF012000].nsp")
    );
    assert_eq!(by_dir("a/b").switch_files, 1);
    assert_eq!(by_dir("x").switch_bytes, 2);
    // a game with no switch beside it: an ordinary pair, no switch files
    assert_eq!(by_dir("lonely").switch_files, 0);
    assert!(by_dir("lonely").game.is_some());
    // a switch tree with no game beside it
    assert_eq!(by_dir("orphan").game, None);
    assert_eq!(by_dir("orphan").switch_files, 1);

    // importing pair x lands only x's switch tree
    let xi = pairs.iter().position(|p| p.dir == "x").unwrap();
    let games = sdmc::extract_game(&t.docs(), &zip, xi, None, None, &mut |_, _| {}).unwrap();
    assert_eq!(games, ["Game Two [0100ABCDEF013000].nsp"]);
    sdmc::import_switch(&t.docs(), TID, &zip, xi, None, None, &mut |_, _| {}).unwrap();
    assert_eq!(t.landed("switch/two/data.bin"), b"22");
    assert!(!sdmc::sdmc_dir(&t.docs(), TID).join("switch/one").exists());
}

/// A ZIP64 archive written by hand: 32-bit fields saturated, the real values in the 0x0001
/// extra field and the 64-bit end record — the shape of a multi-GiB package, at test size.
fn make_zip64(path: &Path, members: &[(&str, &[u8])]) {
    let mut out: Vec<u8> = Vec::new();
    let mut cd: Vec<u8> = Vec::new();
    for (name, data) in members {
        let crc = crc32fast::hash(data);
        let off = out.len() as u64;
        // local header, sizes saturated, zip64 extra with the real ones
        out.extend_from_slice(&[0x50, 0x4b, 3, 4, 45, 0, 0, 0]);
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // extra: tag+len+16
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&0x0001u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(data);
        // central entry, all three 32-bit fields saturated
        cd.extend_from_slice(&[0x50, 0x4b, 1, 2, 45, 0, 45, 0, 0, 0]);
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&[0, 0, 0, 0]);
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        cd.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&28u16.to_le_bytes()); // extra: tag+len+24
        cd.extend_from_slice(&[0; 10]); // comment len, disk, internal attrs, external attrs(4)
        cd.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // local offset
        cd.extend_from_slice(name.as_bytes());
        cd.extend_from_slice(&0x0001u16.to_le_bytes());
        cd.extend_from_slice(&24u16.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u64).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u64).to_le_bytes());
        cd.extend_from_slice(&off.to_le_bytes());
    }
    let cd_off = out.len() as u64;
    out.extend_from_slice(&cd);
    let eocd64_off = out.len() as u64;
    // zip64 end record (56 bytes)
    out.extend_from_slice(&[0x50, 0x4b, 6, 6]);
    out.extend_from_slice(&44u64.to_le_bytes()); // record size after this field
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(members.len() as u64).to_le_bytes());
    out.extend_from_slice(&(members.len() as u64).to_le_bytes());
    out.extend_from_slice(&(cd.len() as u64).to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    // locator (20 bytes)
    out.extend_from_slice(&[0x50, 0x4b, 6, 7]);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&eocd64_off.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    // plain end record, saturated
    out.extend_from_slice(&[0x50, 0x4b, 5, 6, 0, 0, 0, 0]);
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    fs::write(path, out).unwrap();
}

#[test]
fn a_zip64_package_imports() {
    let t = Tmp::new();
    let zip = t.0.join("big.zip");
    make_zip64(
        &zip,
        &[
            ("Port/Game [0100ABCDEF012000].nsp", b"NSP!"),
            ("Port/switch/game/data.bin", b"DATA-DATA"),
        ],
    );
    let pairs = sdmc::pairs(&zip, None).unwrap();
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].dir, "Port");
    assert_eq!(pairs[0].switch_bytes, 9);
    let games = sdmc::extract_game(&t.docs(), &zip, 0, None, None, &mut |_, _| {}).unwrap();
    assert_eq!(games, ["Game [0100ABCDEF012000].nsp"]);
    sdmc::import_switch(&t.docs(), TID, &zip, 0, None, None, &mut |_, _| {}).unwrap();
    assert_eq!(t.landed("switch/game/data.bin"), b"DATA-DATA");
}

#[test]
fn space_is_checked_before_anything_is_written() {
    let t = Tmp::new();
    let zip = t.0.join("port.zip");
    let big = vec![7u8; 1_000_000];
    make_zip(
        &zip,
        &[
            ("Game.nsp", b"NSP!", false),
            ("switch/game/data.bin", &big, true),
        ],
    );
    let need = sdmc::needed(&t.docs(), TID, &zip, 0, None).unwrap();
    assert_eq!(need, 1_000_004); // the game plus the switch peak
    let err = sdmc::import_switch(&t.docs(), TID, &zip, 0, Some(999_999), None, &mut |_, _| {})
        .unwrap_err();
    assert!(err.contains("空间不足"), "{err}");
    assert!(err.contains("还差"), "{err}");
    // nothing landed, no .part residue
    assert_eq!(sdmc::summary(&t.docs(), TID), (0, 0));
    assert!(!sdmc::sdmc_dir(&t.docs(), TID).join("switch").exists());
    // with room, progress ends at the total and never goes backwards
    let mut seen: Vec<(u64, u64)> = Vec::new();
    sdmc::import_switch(&t.docs(), TID, &zip, 0, Some(need), None, &mut |d, tot| {
        seen.push((d, tot))
    })
    .unwrap();
    assert_eq!(seen.last(), Some(&(1_000_000, 1_000_000)));
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
}

#[test]
fn an_encrypted_zip_asks_then_opens_with_the_password() {
    // fixtures made with `zip -P secret123` (ZipCrypto) and pyzipper WZ_AES (AES-256):
    // pkg/Game [0100000000001000].nsp + pkg/switch/{config.ini,sub/deep.bin}
    for fixture in ["zipcrypto.zip", "aes256.zip"] {
        let t = Tmp::new();
        let zip = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture);
        let err = sdmc::pairs(&zip, None).unwrap_err();
        assert_eq!(err, "sdmc-password-needed", "{fixture}");
        let pairs = sdmc::pairs(&zip, Some("secret123")).unwrap();
        assert_eq!(pairs.len(), 1, "{fixture}");
        assert_eq!(pairs[0].switch_files, 2, "{fixture}");
        // wrong password: said as such, nothing landed
        let err =
            sdmc::extract_game(&t.docs(), &zip, 0, None, Some("nope"), &mut |_, _| {}).unwrap_err();
        assert_eq!(err, "sdmc-password-wrong", "{fixture}");
        assert!(!t.docs().join("games/Game [0100000000001000].nsp").exists());
        // right password: game and switch tree land whole
        let games = sdmc::extract_game(&t.docs(), &zip, 0, None, Some("secret123"), &mut |_, _| {})
            .unwrap();
        assert_eq!(games, ["Game [0100000000001000].nsp"], "{fixture}");
        let r = sdmc::import_switch(
            &t.docs(),
            TID,
            &zip,
            0,
            None,
            Some("secret123"),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(r.files, 2, "{fixture}");
        assert!(t.landed("switch/config.ini").starts_with(b"hello switch"));
        assert_eq!(
            t.landed("switch/sub/deep.bin").len(),
            if fixture == "aes256.zip" { 1024 } else { 4 },
            "{fixture}"
        );
    }
}

/// A stored (uncompressed) RAR4 archive, hand-built: signature, main header, one file header
/// per entry, end header. Enough for UnRAR to list and extract.
fn make_rar(path: &Path, entries: &[(&str, &[u8])]) {
    fn header(kind: u8, flags: u16, body: &[u8]) -> Vec<u8> {
        let size = (7 + body.len()) as u16;
        let mut h = Vec::new();
        h.push(kind);
        h.extend_from_slice(&flags.to_le_bytes());
        h.extend_from_slice(&size.to_le_bytes());
        h.extend_from_slice(body);
        let crc = crc32fast::hash(&h) as u16;
        let mut out = crc.to_le_bytes().to_vec();
        out.extend_from_slice(&h);
        out
    }
    let mut out = b"Rar!\x1a\x07\x00".to_vec();
    out.extend(header(0x73, 0x0000, &[0; 6])); // main header
    for (name, data) in entries {
        let mut body = Vec::new();
        body.extend_from_slice(&(data.len() as u32).to_le_bytes()); // pack size
        body.extend_from_slice(&(data.len() as u32).to_le_bytes()); // unpacked size
        body.push(2); // host OS: unix
        body.extend_from_slice(&crc32fast::hash(data).to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes()); // file time
        body.push(29); // unpack version
        body.push(0x30); // method: store
        body.extend_from_slice(&(name.len() as u16).to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes()); // attributes
        body.extend_from_slice(name.as_bytes());
        out.extend(header(0x74, 0x8000, &body));
        out.extend_from_slice(data);
    }
    out.extend(header(0x7B, 0x0000, &[])); // end header
    fs::write(path, out).unwrap();
}

#[test]
fn a_rar_package_pairs_and_imports_like_a_zip() {
    let t = Tmp::new();
    let rar = t.0.join("port.rar");
    make_rar(
        &rar,
        &[
            ("deep/nested/Game [0100000000001000].nsp", b"NSPDATA"),
            ("deep/nested/switch/game/data.bin", b"DATA"),
            ("deep/nested/switch/game/sub/more.bin", b"MORE!"),
            ("readme.txt", b"hi"),
        ],
    );
    let pairs = sdmc::pairs(&rar, None).unwrap();
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].dir, "deep/nested");
    assert_eq!(pairs[0].switch_files, 2);
    let games = sdmc::extract_game(&t.docs(), &rar, 0, None, None, &mut |_, _| {}).unwrap();
    assert_eq!(games, ["Game [0100000000001000].nsp"]);
    assert_eq!(
        fs::read(t.docs().join("games/Game [0100000000001000].nsp")).unwrap(),
        b"NSPDATA"
    );
    let mut seen: Vec<(u64, u64)> = Vec::new();
    let r = sdmc::import_switch(&t.docs(), TID, &rar, 0, None, None, &mut |d, tot| {
        seen.push((d, tot))
    })
    .unwrap();
    assert_eq!(r.files, 2);
    assert_eq!(t.landed("switch/game/data.bin"), b"DATA");
    assert_eq!(t.landed("switch/game/sub/more.bin"), b"MORE!");
    assert_eq!(seen.last(), Some(&(9, 9)));
}
