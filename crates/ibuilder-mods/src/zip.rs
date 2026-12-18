//! A small, read-only .zip reader: the central directory, stored (0) and deflate (8) members, CRC-32 verified, ZIP64 included.
//!
//! A mod archive is a few hundred files; a homebrew port's package is one zip of several GiB (an NSP plus its `switch/` tree), so ZIP64 is read
//! (the 64-bit end-of-central-directory and the 0x0001 extra field) and everything streams: the directory is parsed entry by entry and a member is
//! extracted through a fixed buffer, never held whole. Encrypted members are read with the password the caller was given: traditional ZipCrypto
//! and WinZip AES (AE-1/AE-2, method 99) both stream; a missing or wrong password is said with the `sdmc-password-needed` /
//! `sdmc-password-wrong` sentinels the app turns into its password prompt. Other compression methods are refused, said instead of guessed.
//! A member's name is taken as it is stored (UTF-8 when its flag says so, else the ASCII range as it is and `_` beyond); the caller refuses paths
//! that leave the archive.

use flate2::read::DeflateDecoder;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Member {
    pub name: String,
    pub size: u64,
    csize: u64,
    method: u16,
    crc: u32,
    local: u64,
    pub encrypted: bool,
    /// WinZip AES (extra 0x9901): (version 1=AE-1/2=AE-2, strength 1/2/3, real method).
    aes: Option<(u16, u8, u16)>,
    /// ZipCrypto's check byte: the CRC's top byte, or the DOS time's when a data descriptor
    /// follows the data (flag bit 3).
    check_byte: u8,
}

pub struct Zip {
    file: File,
    pub members: Vec<Member>,
    password: Option<String>,
}

/// The sentinels a missing or wrong password is said with, all the way to the app's prompt.
pub const PASSWORD_NEEDED: &str = "sdmc-password-needed";
pub const PASSWORD_WRONG: &str = "sdmc-password-wrong";

fn u16le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn u64le(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes([
        b[i],
        b[i + 1],
        b[i + 2],
        b[i + 3],
        b[i + 4],
        b[i + 5],
        b[i + 6],
        b[i + 7],
    ])
}
fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

impl Zip {
    pub fn open(path: &Path) -> io::Result<Zip> {
        let mut file = File::open(path)?;
        let len = file.seek(SeekFrom::End(0))?;
        if len < 22 {
            return Err(bad("ce fichier n'est pas une archive zip"));
        }
        // the end-of-central-directory record: in the last 22 + 65535 bytes (the comment is at most 65535)
        let tail_len = len.min(65_557);
        file.seek(SeekFrom::Start(len - tail_len))?;
        let mut tail = vec![0u8; tail_len as usize];
        file.read_exact(&mut tail)?;
        let eocd = (0..=tail.len() - 22)
            .rev()
            .find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
            .ok_or_else(|| {
                bad("ce fichier n'est pas une archive zip (fin de répertoire introuvable)")
            })?;
        let mut count = u16le(&tail, eocd + 10) as u64;
        let mut cd_size = u32le(&tail, eocd + 12) as u64;
        let mut cd_off = u32le(&tail, eocd + 16) as u64;
        if count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_off == 0xFFFF_FFFF {
            // ZIP64: the locator sits in the 20 bytes before the end record, the 64-bit end
            // record it points at carries the real count and directory place
            if eocd < 20 || tail[eocd - 20..eocd - 16] != [0x50, 0x4b, 0x06, 0x07] {
                return Err(bad("archive zip64 illisible (localisateur introuvable)"));
            }
            let at = u64le(&tail, eocd - 20 + 8);
            if at.checked_add(56).is_none_or(|e| e > len) {
                return Err(bad(
                    "archive zip64 illisible (fin de répertoire hors du fichier)",
                ));
            }
            file.seek(SeekFrom::Start(at))?;
            let mut rec = [0u8; 56];
            file.read_exact(&mut rec)?;
            if rec[..4] != [0x50, 0x4b, 0x06, 0x06] {
                return Err(bad("archive zip64 illisible (fin de répertoire abîmée)"));
            }
            count = u64le(&rec, 32);
            cd_size = u64le(&rec, 40);
            cd_off = u64le(&rec, 48);
        }
        if cd_off.checked_add(cd_size).is_none_or(|e| e > len) || count > 4_000_000 {
            return Err(bad("répertoire de l'archive zip illisible"));
        }
        // the directory, entry by entry: a package of several GiB can hold a directory of tens
        // of megabytes, and none of it needs to be in memory at once
        file.seek(SeekFrom::Start(cd_off))?;
        let mut members = Vec::with_capacity(count.min(65_536) as usize);
        let mut left = cd_size;
        for _ in 0..count {
            if left < 46 {
                return Err(bad("répertoire de l'archive zip abîmé"));
            }
            let mut h = [0u8; 46];
            file.read_exact(&mut h)?;
            if h[..4] != [0x50, 0x4b, 0x01, 0x02] {
                return Err(bad("répertoire de l'archive zip abîmé"));
            }
            let flags = u16le(&h, 8);
            let method = u16le(&h, 10);
            let dos_time = u16le(&h, 12);
            let crc = u32le(&h, 16);
            let mut csize = u32le(&h, 20) as u64;
            let mut size = u32le(&h, 24) as u64;
            let (nl, el, cl) = (
                u16le(&h, 28) as usize,
                u16le(&h, 30) as usize,
                u16le(&h, 32) as usize,
            );
            let mut local = u32le(&h, 42) as u64;
            if (46 + nl + el + cl) as u64 > left {
                return Err(bad("répertoire de l'archive zip abîmé"));
            }
            let mut raw = vec![0u8; nl];
            file.read_exact(&mut raw)?;
            let mut extra = vec![0u8; el];
            file.read_exact(&mut extra)?;
            if cl > 0 {
                file.seek(SeekFrom::Current(cl as i64))?;
            }
            left -= (46 + nl + el + cl) as u64;
            // the ZIP64 extra field (0x0001): the 64-bit values, in order, of whichever of
            // size / compressed size / local offset the 32-bit fields left at 0xFFFFFFFF
            let mut aes = None;
            let mut p = 0usize;
            while p + 4 <= extra.len() {
                let (tag, n) = (u16le(&extra, p), u16le(&extra, p + 2) as usize);
                let body = &extra[p + 4..(p + 4 + n).min(extra.len())];
                if tag == 0x9901 && body.len() >= 7 {
                    // WinZip AES: version, vendor "AE", strength, the real method
                    aes = Some((u16le(body, 0), body[4], u16le(body, 5)));
                }
                if tag == 0x0001 {
                    let mut q = 0usize;
                    for slot in [&mut size, &mut csize, &mut local] {
                        if *slot == 0xFFFF_FFFF {
                            if q + 8 > body.len() {
                                return Err(bad("archive zip64 illisible (champ 0x0001 court)"));
                            }
                            *slot = u64le(body, q);
                            q += 8;
                        }
                    }
                }
                p += 4 + n;
            }
            let name = if flags & 0x800 != 0 {
                String::from_utf8_lossy(&raw).into_owned()
            } else {
                raw.iter()
                    .map(|&b| if b < 0x80 { b as char } else { '_' })
                    .collect()
            };
            members.push(Member {
                name,
                size,
                csize,
                method,
                crc,
                local,
                encrypted: flags & 1 != 0,
                aes,
                check_byte: if flags & 0x08 != 0 {
                    (dos_time >> 8) as u8
                } else {
                    (crc >> 24) as u8
                },
            });
        }
        Ok(Zip {
            file,
            members,
            password: None,
        })
    }

    /// The password encrypted members are read with (empty: none).
    pub fn set_password(&mut self, password: Option<&str>) {
        self.password = password.filter(|p| !p.is_empty()).map(str::to_string);
    }

    /// Writes member `i` to `out`, checking its size and CRC-32 (AE-2 members carry no CRC;
    /// their HMAC is checked instead). Returns the byte count.
    pub fn extract(&mut self, i: usize, out: &mut dyn Write) -> io::Result<u64> {
        let m = self.members[i].clone();
        let method = m.aes.map(|(_, _, real)| real).unwrap_or(m.method);
        if method != 0 && method != 8 {
            return Err(bad(&format!(
                "{} : méthode de compression {} non prise en charge",
                m.name, m.method
            )));
        }
        if m.encrypted && self.password.is_none() {
            return Err(bad(PASSWORD_NEEDED));
        }
        self.file.seek(SeekFrom::Start(m.local))?;
        let mut h = [0u8; 30];
        self.file.read_exact(&mut h)?;
        if h[..4] != [0x50, 0x4b, 0x03, 0x04] {
            return Err(bad(&format!("{} : en-tête local abîmé", m.name)));
        }
        let skip = u16le(&h, 26) as i64 + u16le(&h, 28) as i64;
        self.file.seek(SeekFrom::Current(skip))?;

        // The decrypted, still-compressed stream. WinZip AES also authenticates the
        // encrypted bytes (HMAC-SHA1, 10-byte tag after the data): the reader feeds the
        // shared HMAC the ciphertext it reads, and the tag is compared once it is done.
        let mut aes_hmac: Option<std::rc::Rc<std::cell::RefCell<HmacSha1>>> = None;
        let mut aes_version = 0u16;
        let src: Box<dyn Read + '_> = if !m.encrypted {
            Box::new((&mut self.file).take(m.csize))
        } else if let Some((version, strength, _)) = m.aes {
            aes_version = version;
            let (salt_len, key_len) = match strength {
                1 => (8usize, 16usize),
                2 => (12, 24),
                3 => (16, 32),
                _ => return Err(bad(&format!("{} : AES inconnu ({strength})", m.name))),
            };
            if m.csize < (salt_len + 2 + 10) as u64 {
                return Err(bad(&format!("{} : entrée AES trop courte", m.name)));
            }
            let mut salt = vec![0u8; salt_len];
            self.file.read_exact(&mut salt)?;
            let mut check = [0u8; 2];
            self.file.read_exact(&mut check)?;
            let derived = pbkdf2_sha1(
                self.password.as_deref().unwrap_or("").as_bytes(),
                &salt,
                1000,
                2 * key_len + 2,
            );
            if derived[2 * key_len..] != check {
                return Err(bad(PASSWORD_WRONG));
            }
            let data_len = m.csize - (salt_len + 2 + 10) as u64;
            let hmac = std::rc::Rc::new(std::cell::RefCell::new(HmacSha1::new(
                &derived[key_len..2 * key_len],
            )));
            aes_hmac = Some(hmac.clone());
            Box::new(AesCtrReader {
                inner: (&mut self.file).take(data_len),
                cipher: AesKey::new(&derived[..key_len]),
                counter: 1,
                keystream: [0; 16],
                at: 16,
                hmac,
            })
        } else {
            // traditional ZipCrypto: a 12-byte encryption header, its last byte the check
            if m.csize < 12 {
                return Err(bad(&format!("{} : entrée chiffrée trop courte", m.name)));
            }
            let mut keys = ZipCrypto::new(self.password.as_deref().unwrap_or("").as_bytes());
            let mut head = [0u8; 12];
            self.file.read_exact(&mut head)?;
            for b in &mut head {
                *b = keys.decrypt_byte(*b);
            }
            if head[11] != m.check_byte {
                return Err(bad(PASSWORD_WRONG));
            }
            Box::new(ZipCryptoReader {
                inner: (&mut self.file).take(m.csize - 12),
                keys,
            })
        };
        let mut crc = crc32fast::Hasher::new();
        let mut written = 0u64;
        let mut buf = vec![0u8; 1024 * 1024];
        let mut rd: Box<dyn Read + '_> = if method == 0 {
            src
        } else {
            Box::new(DeflateDecoder::new(src))
        };
        loop {
            let n = rd.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > m.size {
                return Err(bad(&format!(
                    "{} : plus grand que son entrée dans l'archive",
                    m.name
                )));
            }
            crc.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        drop(rd);
        if written != m.size {
            return Err(bad(&format!(
                "{} : contenu abîmé (taille ou CRC-32)",
                m.name
            )));
        }
        if let Some(hmac) = aes_hmac {
            let mut tag = [0u8; 10];
            self.file.read_exact(&mut tag)?;
            let want = hmac.borrow().clone().finalize();
            if want[..10] != tag {
                return Err(bad(PASSWORD_WRONG));
            }
        }
        // AE-2 members carry no CRC (the HMAC above is their check); everyone else does
        if aes_version != 2 && crc.finalize() != m.crc {
            // a wrong ZipCrypto password that passed the 1-byte check lands here
            if m.encrypted && m.aes.is_none() {
                return Err(bad(PASSWORD_WRONG));
            }
            return Err(bad(&format!(
                "{} : contenu abîmé (taille ou CRC-32)",
                m.name
            )));
        }
        Ok(written)
    }

    pub fn read(&mut self, i: usize) -> io::Result<Vec<u8>> {
        let mut v = Vec::with_capacity(self.members[i].size.min(64 << 20) as usize);
        self.extract(i, &mut v)?;
        Ok(v)
    }
}

// MARK: - ZipCrypto and WinZip AES, streamed

fn crc32_byte(crc: u32, b: u8) -> u32 {
    // the raw CRC-32 update ZipCrypto's keys use (no final xor, reflected)
    let mut c = crc ^ b as u32;
    for _ in 0..8 {
        c = if c & 1 != 0 {
            (c >> 1) ^ 0xEDB8_8320
        } else {
            c >> 1
        };
    }
    c
}

struct ZipCrypto {
    keys: [u32; 3],
}

impl ZipCrypto {
    fn new(password: &[u8]) -> Self {
        let mut z = ZipCrypto {
            keys: [0x1234_5678, 0x2345_6789, 0x3456_7890],
        };
        for &b in password {
            z.update(b);
        }
        z
    }
    fn update(&mut self, b: u8) {
        self.keys[0] = crc32_byte(self.keys[0], b);
        self.keys[1] = self.keys[1]
            .wrapping_add(self.keys[0] & 0xFF)
            .wrapping_mul(134_775_813)
            .wrapping_add(1);
        self.keys[2] = crc32_byte(self.keys[2], (self.keys[1] >> 24) as u8);
    }
    fn decrypt_byte(&mut self, b: u8) -> u8 {
        let t = self.keys[2] | 2;
        let plain = b ^ ((t.wrapping_mul(t ^ 1) >> 8) as u8);
        self.update(plain);
        plain
    }
}

struct ZipCryptoReader<R: Read> {
    inner: R,
    keys: ZipCrypto,
}

impl<R: Read> Read for ZipCryptoReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        for b in &mut buf[..n] {
            *b = self.keys.decrypt_byte(*b);
        }
        Ok(n)
    }
}

/// HMAC-SHA1, the WinZip AES authentication (and PBKDF2's PRF).
#[derive(Clone)]
struct HmacSha1 {
    inner: sha1::Sha1,
    outer_pad: [u8; 64],
}

impl HmacSha1 {
    fn new(key: &[u8]) -> Self {
        use sha1::Digest;
        let mut k = [0u8; 64];
        if key.len() > 64 {
            let h = sha1::Sha1::digest(key);
            k[..20].copy_from_slice(&h);
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let mut inner = sha1::Sha1::new();
        let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
        inner.update(&ipad);
        let mut outer_pad = [0u8; 64];
        for (o, b) in outer_pad.iter_mut().zip(k.iter()) {
            *o = b ^ 0x5C;
        }
        HmacSha1 { inner, outer_pad }
    }
    fn update(&mut self, data: &[u8]) {
        use sha1::Digest;
        self.inner.update(data);
    }
    fn finalize(self) -> [u8; 20] {
        use sha1::Digest;
        let inner_hash = self.inner.finalize();
        let mut outer = sha1::Sha1::new();
        outer.update(self.outer_pad);
        outer.update(inner_hash);
        outer.finalize().into()
    }
}

fn pbkdf2_sha1(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(dk_len);
    let mut block = 1u32;
    while out.len() < dk_len {
        let mut h = HmacSha1::new(password);
        h.update(salt);
        h.update(&block.to_be_bytes());
        let mut u = h.finalize();
        let mut t = u;
        for _ in 1..iterations {
            let mut h = HmacSha1::new(password);
            h.update(&u);
            u = h.finalize();
            for (a, b) in t.iter_mut().zip(u.iter()) {
                *a ^= b;
            }
        }
        out.extend_from_slice(&t);
        block += 1;
    }
    out.truncate(dk_len);
    out
}

enum AesKey {
    Aes128(aes::Aes128),
    Aes192(aes::Aes192),
    Aes256(aes::Aes256),
}

impl AesKey {
    fn new(key: &[u8]) -> Self {
        use aes::cipher::KeyInit;
        match key.len() {
            16 => AesKey::Aes128(aes::Aes128::new_from_slice(key).expect("16-byte key")),
            24 => AesKey::Aes192(aes::Aes192::new_from_slice(key).expect("24-byte key")),
            _ => AesKey::Aes256(aes::Aes256::new_from_slice(key).expect("32-byte key")),
        }
    }
    fn encrypt_block(&self, block: &mut [u8; 16]) {
        use aes::cipher::{Array, BlockCipherEncrypt};
        let mut b = Array::from(*block);
        match self {
            AesKey::Aes128(c) => c.encrypt_block(&mut b),
            AesKey::Aes192(c) => c.encrypt_block(&mut b),
            AesKey::Aes256(c) => c.encrypt_block(&mut b),
        }
        block.copy_from_slice(&b);
    }
}

/// WinZip AES decryption: AES-CTR with a little-endian counter starting at 1, the ciphertext
/// fed to the shared HMAC as it is read.
struct AesCtrReader<R: Read> {
    inner: R,
    cipher: AesKey,
    counter: u128,
    keystream: [u8; 16],
    at: usize,
    hmac: std::rc::Rc<std::cell::RefCell<HmacSha1>>,
}

impl<R: Read> Read for AesCtrReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n == 0 {
            return Ok(0);
        }
        self.hmac.borrow_mut().update(&buf[..n]);
        for b in &mut buf[..n] {
            if self.at == 16 {
                self.keystream = self.counter.to_le_bytes();
                self.cipher.encrypt_block(&mut self.keystream);
                self.counter += 1;
                self.at = 0;
            }
            *b ^= self.keystream[self.at];
            self.at += 1;
        }
        Ok(n)
    }
}
