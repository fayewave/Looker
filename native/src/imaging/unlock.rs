//! 7z and RAR archives with a password. libarchive reads both but can't decrypt them (it does zips itself), so what it
//! gets is the archive as it would be without the password: the headers written again without their encryption, and each
//! file's packed data decrypted as it's read ([`Unlocked`], a file made of pieces). Everything else (solid archives,
//! links, damage, stopping) goes on as for any other archive. The ciphers and hashes are Windows' own (CNG).
//!
//! 7z: AES-256 is one more coder in a folder's chain, always the first on its packed stream; it's taken out of the chain.
//! Encrypted names are a packed header that's encrypted the same way. Nothing in a 7z says whether a password is right
//! but the checksums of what comes out.
//!
//! RAR 5: AES-256, keys by PBKDF2, a check value to tell a wrong password at once, and file checksums that are mixed
//! with the key (`Sum`: checked here, as libarchive would take them for plain ones). RAR 3 and 4: AES-128, keys by a
//! hash of their own over SHA-1. Older ciphers than those stay locked.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::rc::Rc;

use windows::Win32::Security::Cryptography::{
    BCRYPT_AES_CBC_ALG_HANDLE, BCRYPT_ALG_HANDLE, BCRYPT_FLAGS, BCRYPT_HASH_HANDLE, BCRYPT_HMAC_SHA256_ALG_HANDLE, BCRYPT_KEY_HANDLE, BCRYPT_SHA1_ALG_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDecrypt, BCryptDeriveKeyPBKDF2,
    BCryptDestroyHash, BCryptDestroyKey, BCryptDuplicateHash, BCryptFinishHash, BCryptGenerateSymmetricKey, BCryptHash, BCryptHashData,
};

/// Why an archive couldn't be unlocked.
#[derive(Debug, PartialEq)]
pub enum Why {
    /// It needs a password, and none was given.
    Locked,
    Wrong,
    Other(String),
}

impl From<std::io::Error> for Why {
    fn from(e: std::io::Error) -> Why {
        Why::Other(e.to_string())
    }
}

fn damaged() -> Why {
    Why::Other("the archive is damaged".into())
}

type Res<T> = Result<T, Why>;

/// The most header bytes read into memory.
const MOST_HEADER: u64 = 256 << 20;
/// The most rounds of hashing an archive's keys may take, all together: some seconds. Each salt needs a key of its own, so a
/// made-up archive could ask for hours of it. (RAR 3's are all the same length, and real ones can have a salt for each file.)
const MOST_ROUNDS: u64 = 1 << 27;
/// How much of it is handed over at a time.
const CHUNK: u64 = 1 << 18;

// --- Ciphers and hashes ------------------------------------------------------------------------------------

struct Aes(BCRYPT_KEY_HANDLE);

impl Drop for Aes {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(self.0);
        }
    }
}

impl Aes {
    /// `key` is 16 or 32 bytes.
    fn new(key: &[u8]) -> Res<Aes> {
        let mut h = BCRYPT_KEY_HANDLE::default();
        let r = unsafe { BCryptGenerateSymmetricKey(BCRYPT_AES_CBC_ALG_HANDLE, &mut h, None, key, 0) };
        if r.is_err() { Err(Why::Other("Windows couldn't decrypt it".into())) } else { Ok(Aes(h)) }
    }

    /// CBC, whole blocks.
    fn decrypt(&self, iv: &[u8; 16], data: &[u8]) -> Res<Vec<u8>> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let (mut iv, mut out, mut n) = (*iv, vec![0u8; data.len()], 0u32);
        let r = unsafe { BCryptDecrypt(self.0, Some(data), None, Some(&mut iv), Some(&mut out), &mut n, BCRYPT_FLAGS(0)) };
        if r.is_err() || n as usize != data.len() { Err(Why::Other("Windows couldn't decrypt it".into())) } else { Ok(out) }
    }
}

struct Hash(BCRYPT_HASH_HANDLE);

impl Drop for Hash {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyHash(self.0);
        }
    }
}

impl Hash {
    fn new(alg: BCRYPT_ALG_HANDLE) -> Hash {
        let mut h = BCRYPT_HASH_HANDLE::default();
        unsafe {
            let _ = BCryptCreateHash(alg, &mut h, None, None, 0);
        }
        Hash(h)
    }

    fn add(&self, b: &[u8]) {
        unsafe {
            let _ = BCryptHashData(self.0, b, 0);
        }
    }

    fn finish<const N: usize>(self) -> [u8; N] {
        let mut out = [0u8; N];
        unsafe {
            let _ = BCryptFinishHash(self.0, &mut out, 0);
        }
        out
    }

    /// What it comes to so far; more can be added after.
    fn so_far<const N: usize>(&self) -> [u8; N] {
        let mut h = BCRYPT_HASH_HANDLE::default();
        unsafe {
            let _ = BCryptDuplicateHash(self.0, &mut h, None, 0);
        }
        Hash(h).finish()
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    unsafe {
        let _ = BCryptHash(BCRYPT_HMAC_SHA256_ALG_HANDLE, Some(key), data, &mut out);
    }
    out
}

fn crc32(b: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(b);
    c.sum()
}

fn utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

// --- The archive without its encryption ---------------------------------------------------------------------

enum Src {
    Bytes(Vec<u8>),
    /// The archive's own bytes, from here.
    File(u64),
    /// Encrypted ones, from here.
    Aes(u64, Rc<Aes>, [u8; 16]),
}

struct Piece {
    start: u64,
    len: u64,
    src: Src,
}

/// A RAR 5 file's checksum, mixed with its key.
pub struct Sum {
    crc: u32,
    key: [u8; 32],
}

impl Sum {
    /// Whether it's that of a file whose plain checksum is `crc`.
    pub fn fits(&self, crc: u32) -> bool {
        let h = hmac_sha256(&self.key, &crc.to_le_bytes());
        h.chunks_exact(4).fold(0, |a, c| a ^ u32::from_le_bytes(c.try_into().unwrap())) == self.crc
    }
}

/// The unlocked archive, read through libarchive's callbacks.
pub struct Unlocked {
    file: File,
    pieces: Vec<Piece>,
    len: u64,
    pos: u64,
    buf: Vec<u8>,
    /// For each entry in order, the checksum libarchive can't check.
    pub sums: Vec<Option<Sum>>,
    /// For each entry in order, whether it was decrypted with nothing to tell if the password was its own (RAR4).
    pub unsure: Vec<bool>,
}

impl Unlocked {
    fn new(file: File) -> Unlocked {
        Unlocked { file, pieces: Vec::new(), len: 0, pos: 0, buf: Vec::new(), sums: Vec::new(), unsure: Vec::new() }
    }

    /// (A damaged archive's sizes can add up to more than a file's can: libarchive counts in i64.)
    fn push(&mut self, len: u64, src: Src) -> Res<()> {
        let end = self.len.checked_add(len).filter(|e| *e <= i64::MAX as u64).ok_or_else(damaged)?;
        if len > 0 {
            self.pieces.push(Piece { start: self.len, len, src });
            self.len = end;
        }
        Ok(())
    }

    fn push_bytes(&mut self, b: Vec<u8>) -> Res<()> {
        self.push(b.len() as u64, Src::Bytes(b))
    }

    fn fill(&mut self) -> Res<()> {
        self.buf.clear();
        if self.pos >= self.len {
            return Ok(());
        }
        let i = self.pieces.partition_point(|p| p.start + p.len <= self.pos);
        let p = &self.pieces[i];
        let off = self.pos - p.start;
        let n = (p.len - off).min(CHUNK);
        match &p.src {
            Src::Bytes(b) => self.buf.extend_from_slice(&b[off as usize..(off + n) as usize]),
            Src::File(at) => self.buf = read_at(&mut self.file, at + off, n)?,
            Src::Aes(at, key, iv) => {
                let skip = off % 16;
                let from = off - skip;
                let mut plain = decrypt_at(&mut self.file, *at, key, iv, from, skip + n)?;
                plain.truncate((skip + n) as usize);
                // (Nothing there past the end of a cut-off archive.)
                plain.drain(..plain.len().min(skip as usize));
                self.buf = plain;
            }
        }
        self.pos += self.buf.len() as u64;
        Ok(())
    }

    /// libarchive's read callback.
    pub unsafe extern "C" fn read_cb(_: *mut c_void, me: *mut c_void, out: *mut *const c_void) -> isize {
        let me = unsafe { &mut *(me as *mut Unlocked) };
        let ok = me.fill().is_ok();
        unsafe { *out = me.buf.as_ptr() as *const c_void };
        if ok { me.buf.len() as isize } else { -30 } // ARCHIVE_FATAL
    }

    pub unsafe extern "C" fn skip_cb(_: *mut c_void, me: *mut c_void, by: i64) -> i64 {
        let me = unsafe { &mut *(me as *mut Unlocked) };
        let by = (by.max(0) as u64).min(me.len.saturating_sub(me.pos));
        me.pos += by;
        by as i64
    }

    pub unsafe extern "C" fn seek_cb(_: *mut c_void, me: *mut c_void, to: i64, whence: i32) -> i64 {
        let me = unsafe { &mut *(me as *mut Unlocked) };
        let base = match whence {
            0 => 0,
            1 => me.pos as i64,
            _ => me.len as i64,
        };
        me.pos = base.saturating_add(to).clamp(0, me.len as i64) as u64;
        me.pos as i64
    }
}

/// Exactly `n` bytes at `at`, or fewer at the file's end.
fn read_at(f: &mut File, at: u64, n: u64) -> Res<Vec<u8>> {
    f.seek(SeekFrom::Start(at))?;
    let mut b = Vec::new();
    f.take(n).read_to_end(&mut b)?;
    Ok(b)
}

fn read_exact_at(f: &mut File, at: u64, n: u64) -> Res<Vec<u8>> {
    if n > MOST_HEADER {
        return Err(damaged());
    }
    let b = read_at(f, at, n)?;
    if b.len() as u64 == n { Ok(b) } else { Err(damaged()) }
}

/// The data encrypted from `at` in the file, decrypted from `off` in it (a whole block) for at least `n` bytes.
fn decrypt_at(f: &mut File, at: u64, key: &Aes, iv: &[u8; 16], off: u64, n: u64) -> Res<Vec<u8>> {
    let n = n.div_ceil(16) * 16;
    let (iv, mut data) = if off == 0 {
        (*iv, read_at(f, at, n)?)
    } else {
        // (Each block's vector is the one before it.)
        let mut b = read_at(f, at + off - 16, n + 16)?;
        if b.len() < 16 {
            return Err(damaged());
        }
        let data = b.split_off(16);
        (b.try_into().unwrap(), data)
    };
    data.truncate(data.len() / 16 * 16);
    key.decrypt(&iv, &data)
}

/// The archive at `path` without its encryption, for password `pw`; None when it isn't a 7z or RAR with any. Without a
/// password it only says whether there is any.
pub fn open(path: &Path, pw: Option<&str>) -> Res<Option<Unlocked>> {
    let mut f = File::open(path)?;
    let sig = read_at(&mut f, 0, 8)?;
    if sig.starts_with(b"7z\xBC\xAF\x27\x1C") {
        seven(f, pw)
    } else if sig.starts_with(b"Rar!\x1A\x07\x01\x00") {
        rar5(f, pw)
    } else if sig.starts_with(b"Rar!\x1A\x07\x00") {
        rar4(f, pw)
    } else {
        Ok(None)
    }
}

// --- 7z ------------------------------------------------------------------------------------------------------

const AES_7Z: [u8; 4] = [0x06, 0xF1, 0x07, 0x01];

/// Header bytes read front to back.
struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: u64) -> Res<&'a [u8]> {
        if n > self.0.len() as u64 {
            return Err(damaged());
        }
        let (a, b) = self.0.split_at(n as usize);
        self.0 = b;
        Ok(a)
    }

    fn u8(&mut self) -> Res<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Res<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    /// 7z's number: the first byte's leading ones say how many bytes follow.
    fn num(&mut self) -> Res<u64> {
        let first = self.u8()?;
        let more = first.leading_ones().min(8) as u64;
        let mut v = 0u64;
        for (i, b) in self.take(more)?.iter().enumerate() {
            v |= (*b as u64) << (8 * i);
        }
        if more < 7 {
            v |= ((first as u64) & ((1 << (7 - more)) - 1)) << (8 * more);
        }
        Ok(v)
    }

    /// A count of things that take at least a byte each.
    fn count(&mut self) -> Res<usize> {
        let n = self.num()?;
        if n > self.0.len() as u64 { Err(damaged()) } else { Ok(n as usize) }
    }

    /// RAR 5's number: seven bits a byte, the lowest first.
    fn vint(&mut self) -> Res<u64> {
        let mut v = 0u64;
        for i in 0..10 {
            let b = self.u8()?;
            v |= ((b & 0x7F) as u64).checked_shl(7 * i).unwrap_or(0);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(damaged())
    }
}

fn put_num(out: &mut Vec<u8>, v: u64) {
    // (Any length is valid; the longest is the simplest.)
    if v < 0x80 {
        out.push(v as u8);
    } else {
        out.push(0xFF);
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn put_vint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[derive(Clone)]
struct Coder {
    id: Vec<u8>,
    ins: usize,
    outs: usize,
    props: Option<Vec<u8>>,
}

#[derive(Clone)]
struct Folder {
    coders: Vec<Coder>,
    /// (in stream, the out stream it takes).
    binds: Vec<(usize, usize)>,
    /// The in stream each packed stream goes to.
    packed: Vec<usize>,
    /// Each out stream's size.
    sizes: Vec<u64>,
}

impl Folder {
    fn read(c: &mut Cur) -> Res<Folder> {
        let n = c.count()?;
        if n == 0 || n > 32 {
            return Err(damaged());
        }
        let (mut coders, mut ins, mut outs) = (Vec::new(), 0, 0);
        for _ in 0..n {
            let b = c.u8()?;
            let id = c.take((b & 0xF) as u64)?.to_vec();
            let (i, o) = if b & 0x10 != 0 { (c.count()?, c.count()?) } else { (1, 1) };
            let props = if b & 0x20 != 0 {
                let n = c.num()?;
                Some(c.take(n)?.to_vec())
            } else {
                None
            };
            if i > 32 || o > 32 {
                return Err(damaged());
            }
            ins += i;
            outs += o;
            coders.push(Coder { id, ins: i, outs: o, props });
        }
        if outs == 0 || ins + 1 < outs {
            return Err(damaged());
        }
        let mut binds = Vec::new();
        for _ in 0..outs - 1 {
            binds.push((c.num()? as usize, c.num()? as usize));
        }
        let left = ins - (outs - 1);
        let packed = if left == 1 {
            vec![(0..ins).find(|i| !binds.iter().any(|b| b.0 == *i)).ok_or_else(damaged)?]
        } else {
            (0..left).map(|_| c.num().map(|n| n as usize)).collect::<Res<_>>()?
        };
        Ok(Folder { coders, binds, packed, sizes: vec![0; outs] })
    }

    fn write(&self, out: &mut Vec<u8>) {
        put_num(out, self.coders.len() as u64);
        for c in &self.coders {
            let complex = c.ins != 1 || c.outs != 1;
            out.push(c.id.len() as u8 | if complex { 0x10 } else { 0 } | if c.props.is_some() { 0x20 } else { 0 });
            out.extend_from_slice(&c.id);
            if complex {
                put_num(out, c.ins as u64);
                put_num(out, c.outs as u64);
            }
            if let Some(p) = &c.props {
                put_num(out, p.len() as u64);
                out.extend_from_slice(p);
            }
        }
        for (i, o) in &self.binds {
            put_num(out, *i as u64);
            put_num(out, *o as u64);
        }
        if self.packed.len() > 1 {
            for p in &self.packed {
                put_num(out, *p as u64);
            }
        }
    }

    fn encrypted(&self) -> bool {
        self.coders.iter().any(|c| c.id == AES_7Z)
    }

    /// Takes the AES coders out. For each packed stream: how it was encrypted (the coder's properties) and its size
    /// without the padding.
    fn strip(&mut self) -> Res<Vec<Option<(Vec<u8>, u64)>>> {
        let mut out = vec![None; self.packed.len()];
        while let Some(k) = self.coders.iter().position(|c| c.id == AES_7Z) {
            let i: usize = self.coders[..k].iter().map(|c| c.ins).sum();
            let o: usize = self.coders[..k].iter().map(|c| c.outs).sum();
            let c = &self.coders[k];
            let at = self.packed.iter().position(|p| *p == i).filter(|_| c.ins == 1 && c.outs == 1);
            let at = at.ok_or_else(|| Why::Other("it's encrypted in a way Looker can't read".into()))?;
            out[at] = Some((c.props.clone().unwrap_or_default(), *self.sizes.get(o).ok_or_else(damaged)?));
            let Some(b) = self.binds.iter().position(|b| b.1 == o) else {
                // Nothing but encryption: stored as it is.
                self.coders[k] = Coder { id: vec![0], ins: 1, outs: 1, props: None };
                continue;
            };
            self.packed[at] = self.binds.remove(b).0;
            self.coders.remove(k);
            self.sizes.remove(o);
            for p in &mut self.packed {
                *p -= (*p > i) as usize;
            }
            for (x, y) in &mut self.binds {
                *x -= (*x > i) as usize;
                *y -= (*y > o) as usize;
            }
        }
        Ok(out)
    }
}

/// A 7z's packed streams and folders.
struct Streams {
    pos: u64,
    packs: Vec<u64>,
    folders: Vec<Folder>,
    /// The folders' checksums, as written, and the first one's.
    digests: Vec<u8>,
    crc: Option<u32>,
}

impl Streams {
    /// From after the StreamsInfo mark, to after UnpackInfo's end.
    fn read(c: &mut Cur) -> Res<Streams> {
        let mut s = Streams { pos: 0, packs: Vec::new(), folders: Vec::new(), digests: Vec::new(), crc: None };
        let mut id = c.u8()?;
        if id == 0x06 {
            s.pos = c.num()?;
            let n = c.count()?;
            loop {
                match c.u8()? {
                    0x09 => s.packs = (0..n).map(|_| c.num()).collect::<Res<_>>()?,
                    0x0A => {
                        digests(c, n)?;
                    }
                    0x00 => break,
                    _ => return Err(damaged()),
                }
            }
            if s.packs.len() != n {
                return Err(damaged());
            }
            id = c.u8()?;
        }
        if id != 0x07 || c.u8()? != 0x0B {
            return Err(damaged());
        }
        let n = c.count()?;
        if c.u8()? != 0 {
            return Err(damaged()); // (kept elsewhere: nothing writes that)
        }
        s.folders = (0..n).map(|_| Folder::read(c)).collect::<Res<_>>()?;
        if c.u8()? != 0x0C {
            return Err(damaged());
        }
        for f in &mut s.folders {
            for z in &mut f.sizes {
                *z = c.num()?;
            }
        }
        loop {
            let before = c.0;
            match c.u8()? {
                0x0A => {
                    s.crc = digests(c, n)?;
                    s.digests = before[..before.len() - c.0.len()].to_vec();
                }
                0x00 => break,
                _ => return Err(damaged()),
            }
        }
        if s.folders.iter().map(|f| f.packed.len()).sum::<usize>() != s.packs.len() {
            return Err(damaged());
        }
        Ok(s)
    }

    /// The packed streams with their encryption off: where each is, how long, and its key. `f` gets each in order.
    fn unlock(&mut self, keys: &mut Keys7, mut f: impl FnMut(u64, Src) -> Res<()>) -> Res<()> {
        let mut at = 32u64.checked_add(self.pos).ok_or_else(damaged)?;
        let mut k = 0;
        for d in &mut self.folders {
            for how in d.strip()? {
                let pack = self.packs[k];
                match how {
                    Some((props, len)) => {
                        if len > pack {
                            return Err(damaged());
                        }
                        let (key, iv) = keys.of(&props)?;
                        self.packs[k] = len;
                        f(len, Src::Aes(at, key, iv))?;
                    }
                    None => f(pack, Src::File(at))?,
                }
                at = at.checked_add(pack).ok_or_else(damaged)?;
                k += 1;
            }
        }
        Ok(())
    }

    fn write(&self, out: &mut Vec<u8>) {
        if !self.packs.is_empty() {
            out.push(0x06);
            put_num(out, 0);
            put_num(out, self.packs.len() as u64);
            out.push(0x09);
            for p in &self.packs {
                put_num(out, *p);
            }
            out.push(0);
        }
        out.extend_from_slice(&[0x07, 0x0B]);
        put_num(out, self.folders.len() as u64);
        out.push(0);
        for f in &self.folders {
            f.write(out);
        }
        out.push(0x0C);
        for z in self.folders.iter().flat_map(|f| &f.sizes) {
            put_num(out, *z);
        }
        out.extend_from_slice(&self.digests);
        out.push(0);
    }
}

/// Passes over `n` checksums; gives the first, when it has one.
fn digests(c: &mut Cur, n: usize) -> Res<Option<u32>> {
    let (mut count, mut first) = (n, n > 0);
    if c.u8()? == 0 {
        let bits = c.take(n.div_ceil(8) as u64)?;
        let on = |i: usize| bits[i / 8] & (0x80 >> (i % 8)) != 0;
        count = (0..n).filter(|i| on(*i)).count();
        first = n > 0 && on(0);
    }
    let b = c.take(count as u64 * 4)?;
    Ok(first.then(|| u32::from_le_bytes(b[..4].try_into().unwrap())))
}

fn more_rounds(so_far: &mut u64, n: u64) -> Res<()> {
    *so_far += n;
    if *so_far > MOST_ROUNDS { Err(Why::Other("it would take too long to unlock".into())) } else { Ok(()) }
}

/// The keys a 7z's password gives (one for each salt).
struct Keys7 {
    pw: Vec<u8>,
    rounds: u64,
    known: HashMap<(u8, Vec<u8>), Rc<Aes>>,
}

impl Keys7 {
    /// The key and first vector for an AES coder's properties.
    fn of(&mut self, props: &[u8]) -> Res<(Rc<Aes>, [u8; 16])> {
        let mut c = Cur(props);
        let b = c.u8()?;
        let (mut salt, mut iv) = (Vec::new(), [0u8; 16]);
        if b & 0xC0 != 0 {
            let d = c.u8()?;
            salt = c.take((b >> 7) as u64 + (d >> 4) as u64)?.to_vec();
            let v = c.take((b >> 6 & 1) as u64 + (d & 15) as u64)?;
            iv[..v.len()].copy_from_slice(v);
        }
        let power = b & 0x3F;
        if let Some(k) = self.known.get(&(power, salt.clone())) {
            return Ok((k.clone(), iv));
        }
        let key: [u8; 32] = if power == 0x3F {
            let mut k = [0u8; 32];
            for (to, from) in k.iter_mut().zip(salt.iter().chain(&self.pw)) {
                *to = *from;
            }
            k
        } else if power > 24 {
            return Err(Why::Other("it's encrypted in a way Looker can't read".into()));
        } else {
            more_rounds(&mut self.rounds, 1u64 << power)?;
            let h = Hash::new(BCRYPT_SHA256_ALG_HANDLE);
            let mut round = salt.clone();
            round.extend_from_slice(&self.pw);
            let mut b = Vec::new();
            for n in 0..1u64 << power {
                b.extend_from_slice(&round);
                b.extend_from_slice(&n.to_le_bytes());
                if b.len() > 1 << 15 {
                    h.add(&b);
                    b.clear();
                }
            }
            h.add(&b);
            h.finish()
        };
        let k = Rc::new(Aes::new(&key)?);
        self.known.insert((power, salt), k.clone());
        Ok((k, iv))
    }
}

/// A packed 7z header unpacked: LZMA or LZMA2, by the liblzma libarchive uses.
fn unpack(coder: &Coder, data: Vec<u8>, size: usize) -> Res<Vec<u8>> {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW};
    use windows::core::{HSTRING, s};
    let id = match coder.id.as_slice() {
        [0] => return Ok(data),
        [3, 1, 1] => 0x4000_0000_0000_0001u64,
        [0x21] => 0x21,
        _ => return Err(Why::Other("its list of files is packed in a way Looker can't read".into())),
    };
    #[repr(C)]
    struct Filter {
        id: u64,
        options: *mut c_void,
    }
    type Props = unsafe extern "C" fn(*mut Filter, *const c_void, *const u8, usize) -> i32;
    type Decode = unsafe extern "C" fn(*const Filter, *const c_void, *const u8, *mut usize, usize, *mut u8, *mut usize, usize) -> i32;
    let missing = || Why::Other("liblzma.dll is missing".into());
    let dll = super::heif::codecs_dir().ok_or_else(missing)?.join("liblzma.dll");
    let props = coder.props.clone().unwrap_or_default();
    let mut out = vec![0u8; size];
    unsafe {
        let m = LoadLibraryExW(&HSTRING::from(dll.as_os_str()), None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS).map_err(|_| missing())?;
        let set: Props = std::mem::transmute(GetProcAddress(m, s!("lzma_properties_decode")).ok_or_else(missing)?);
        let decode: Decode = std::mem::transmute(GetProcAddress(m, s!("lzma_raw_buffer_decode")).ok_or_else(missing)?);
        let mut filters = [Filter { id, options: std::ptr::null_mut() }, Filter { id: u64::MAX, options: std::ptr::null_mut() }];
        if set(&mut filters[0], std::ptr::null(), props.as_ptr(), props.len()) != 0 {
            return Err(damaged());
        }
        // (The dictionary's size comes first in them, and is asked for whole: no more than there is to unpack.)
        if let Some(dict) = (filters[0].options as *mut u32).as_mut() {
            *dict = (*dict).min(size.max(4096) as u32);
        }
        // (The options it made, a hundred bytes, are never freed. Without an end mark it says the data was cut short,
        // with all of it there: the caller checks the checksum.)
        let (mut i, mut o) = (0, 0);
        decode(filters.as_ptr(), std::ptr::null(), data.as_ptr(), &mut i, data.len(), out.as_mut_ptr(), &mut o, size);
    }
    Ok(out)
}

fn seven(mut f: File, pw: Option<&str>) -> Res<Option<Unlocked>> {
    let sig = read_exact_at(&mut f, 0, 32)?;
    let mut c = Cur(&sig[12..]);
    let (at, n) = (u64::from_le_bytes(c.take(8)?.try_into().unwrap()), u64::from_le_bytes(c.take(8)?.try_into().unwrap()));
    if n == 0 {
        return Ok(None);
    }
    let mut head = read_exact_at(&mut f, at.checked_add(32).ok_or_else(damaged)?, n)?;
    if crc32(&head) != c.u32()? {
        return Err(damaged());
    }
    let mut keys = Keys7 { pw: utf16le(pw.unwrap_or_default()), rounds: 0, known: HashMap::new() };
    let mut packed = 0;
    while head.first() == Some(&0x17) {
        packed += 1;
        let mut s = Streams::read(&mut Cur(&head[1..]))?;
        if s.folders.len() != 1 || packed > 4 {
            return Err(damaged());
        }
        let locked = s.folders[0].encrypted();
        if locked && pw.is_none() {
            return Err(Why::Locked);
        }
        let mut data = None;
        s.unlock(&mut keys, |len, src| {
            if len > MOST_HEADER {
                return Err(damaged());
            }
            let mut b = match src {
                Src::File(at) => read_exact_at(&mut f, at, len)?,
                Src::Aes(at, key, iv) => decrypt_at(&mut f, at, &key, &iv, 0, len)?,
                Src::Bytes(b) => b,
            };
            b.truncate(len as usize);
            data = Some(b);
            Ok(())
        })?;
        let d = &s.folders[0];
        let size = *d.sizes.first().ok_or_else(damaged)?;
        if d.coders.len() != 1 || size > MOST_HEADER {
            return Err(Why::Other("its list of files is packed in a way Looker can't read".into()));
        }
        head = unpack(&d.coders[0], data.ok_or_else(damaged)?, size as usize)?;
        let right = s.crc.map_or(matches!(head.first(), Some(1 | 0x17)), |crc| crc == crc32(&head));
        if !right {
            return Err(if locked { Why::Wrong } else { damaged() });
        }
    }
    let mut c = Cur(&head);
    if c.u8()? != 1 {
        return Err(damaged());
    }
    let mut out = vec![1u8];
    loop {
        match c.u8()? {
            0x04 => break,
            0x02 => loop {
                // The archive's own properties: no use here.
                if c.u8()? == 0 {
                    break;
                }
                let n = c.num()?;
                c.take(n)?;
            },
            // No file has anything in it.
            0x05 => {
                out.push(0x05);
                break;
            }
            _ => return Ok(None),
        }
    }
    if out.last() == Some(&0x05) {
        if packed == 0 || pw.is_none() {
            return Ok(None);
        }
        let mut u = Unlocked::new(f);
        u.push_bytes(vec![0; 32])?;
        out.extend_from_slice(c.0);
        finish7(&mut u, &sig, out)?;
        return Ok(Some(u));
    }
    let mut s = Streams::read(&mut c)?;
    if packed_plainly(&s) {
        // (With its names locked the list still has to come from here.)
        if !matches!(pw, Some(_) if packed > 0) {
            return Ok(None);
        }
    } else if pw.is_none() {
        return Err(Why::Locked);
    }
    let mut u = Unlocked::new(f);
    u.push_bytes(vec![0; 32])?;
    s.unlock(&mut keys, |len, src| u.push(len, src))?;
    out.push(0x04);
    s.write(&mut out);
    out.extend_from_slice(c.0);
    finish7(&mut u, &sig, out)?;
    Ok(Some(u))
}

/// The header `out` after what's packed, and the signature header that says so.
fn finish7(u: &mut Unlocked, sig: &[u8], out: Vec<u8>) -> Res<()> {
    let mut start = Vec::new();
    start.extend_from_slice(&(u.len - 32).to_le_bytes());
    start.extend_from_slice(&(out.len() as u64).to_le_bytes());
    start.extend_from_slice(&crc32(&out).to_le_bytes());
    let mut first = sig[..8].to_vec();
    first.extend_from_slice(&crc32(&start).to_le_bytes());
    first.extend_from_slice(&start);
    u.pieces[0].src = Src::Bytes(first);
    u.push_bytes(out)
}

fn packed_plainly(s: &Streams) -> bool {
    !s.folders.iter().any(Folder::encrypted)
}

// --- RAR 5 ---------------------------------------------------------------------------------------------------

/// What a RAR 5 password gives for one salt.
#[derive(Clone)]
struct Key5 {
    aes: Rc<Aes>,
    /// Mixed into the files' checksums.
    sum: [u8; 32],
    /// To tell whether the password is the right one.
    check: [u8; 8],
}

struct Keys5 {
    pw: Vec<u8>,
    rounds: u64,
    known: HashMap<(u8, [u8; 16]), Key5>,
}

impl Keys5 {
    fn of(&mut self, power: u8, salt: [u8; 16]) -> Res<Key5> {
        if let Some(k) = self.known.get(&(power, salt)) {
            return Ok(k.clone());
        }
        if power > 24 {
            return Err(Why::Other("it's encrypted in a way Looker can't read".into()));
        }
        more_rounds(&mut self.rounds, 3u64 << power)?;
        let derive = |more: u64| {
            let mut out = [0u8; 32];
            let r = unsafe { BCryptDeriveKeyPBKDF2(BCRYPT_HMAC_SHA256_ALG_HANDLE, Some(&self.pw), Some(&salt), (1u64 << power) + more, &mut out, 0) };
            if r.is_err() { Err(Why::Other("Windows couldn't decrypt it".into())) } else { Ok(out) }
        };
        let (key, sum, last) = (derive(0)?, derive(16)?, derive(32)?);
        let mut check = [0u8; 8];
        for (i, b) in last.iter().enumerate() {
            check[i % 8] ^= b;
        }
        let k = Key5 { aes: Rc::new(Aes::new(&key)?), sum, check };
        self.known.insert((power, salt), k.clone());
        Ok(k)
    }
}

/// How one file, or the headers, are encrypted: the key, and whether the archive says the password is the wrong one.
fn crypt5(c: &mut Cur, keys: &mut Keys5, file: bool) -> Res<(Key5, [u8; 16], u64, bool)> {
    if c.vint()? != 0 {
        return Err(Why::Other("it's encrypted in a way Looker can't read".into()));
    }
    let flags = c.vint()?;
    let power = c.u8()?;
    let salt: [u8; 16] = c.take(16)?.try_into().unwrap();
    let iv: [u8; 16] = if file { c.take(16)?.try_into().unwrap() } else { [0; 16] };
    let key = keys.of(power, salt)?;
    let mut wrong = false;
    if flags & 1 != 0 {
        let b = c.take(12)?;
        // (A damaged check value says nothing.)
        let sum: [u8; 32] = Hash::new(BCRYPT_SHA256_ALG_HANDLE).with(&b[..8]).finish();
        wrong = sum[..4] == b[8..] && b[..8] != key.check;
    }
    Ok((key, iv, flags, wrong))
}

impl Hash {
    fn with(self, b: &[u8]) -> Hash {
        self.add(b);
        self
    }
}

fn block5(body: &[u8]) -> Vec<u8> {
    let mut sized = Vec::new();
    put_vint(&mut sized, body.len() as u64);
    sized.extend_from_slice(body);
    let mut out = crc32(&sized).to_le_bytes().to_vec();
    out.extend_from_slice(&sized);
    out
}

/// Where a file's packed data really ends: it's padded to whole blocks when it's encrypted, and libarchive would take the
/// padding for more of it. `len` when that can't be told.
fn end5(f: &mut File, at: u64, key: &Aes, iv: &[u8; 16], len: u64) -> u64 {
    // (Some at a time: a made-up file can be blocks of three bytes each.)
    const SOME: u64 = 4096;
    let (mut off, mut from, mut some) = (0u64, 0u64, Vec::new());
    loop {
        if off + 5 > from + some.len() as u64 {
            from = off / 16 * 16;
            let Ok(b) = decrypt_at(f, at, key, iv, from, SOME) else { return len };
            some = b;
        }
        let b = some.get((off - from) as usize..).unwrap_or_default();
        let [flags, sum, rest @ ..] = b else { return len };
        let n = (flags >> 3 & 3) as usize + 1;
        if n > 3 || rest.len() < n || rest[..n].iter().fold(0x5A ^ flags, |a, b| a ^ b) != *sum {
            return len;
        }
        let size = rest[..n].iter().rev().fold(0u64, |a, b| a << 8 | *b as u64);
        off += 2 + n as u64 + size;
        if off > len {
            return len;
        }
        if flags & 0x40 != 0 {
            return off;
        }
    }
}

fn rar5(mut f: File, pw: Option<&str>) -> Res<Option<Unlocked>> {
    let total = f.metadata()?.len();
    let mut keys = Keys5 { pw: pw.unwrap_or_default().chars().take(127).collect::<String>().into_bytes(), rounds: 0, known: HashMap::new() };
    let mut u = Unlocked::new(f.try_clone()?);
    u.push_bytes(b"Rar!\x1A\x07\x01\x00".to_vec())?;
    let mut names: Option<Key5> = None;
    let (mut any, mut right, mut wrong) = (false, false, false);
    let mut pos = 8u64;
    while pos < total {
        // The block: its checksum, its size, and as many bytes.
        let (start, whole) = match &names {
            Some(k) => {
                let iv: [u8; 16] = match read_exact_at(&mut f, pos, 16) {
                    Ok(b) => b.try_into().unwrap(),
                    Err(_) => break,
                };
                let head = decrypt_at(&mut f, pos + 16, &k.aes, &iv, 0, 16)?;
                let mut c = Cur(head.get(4..).unwrap_or_default());
                let Ok(size) = c.vint() else { break };
                let n = (head.len() as u64 - c.0.len() as u64).saturating_add(size);
                if !(6..=4 << 20).contains(&n) {
                    return if right { break } else { Err(Why::Wrong) };
                }
                let mut b = decrypt_at(&mut f, pos + 16, &k.aes, &iv, 0, n)?;
                if (b.len() as u64) < n {
                    break;
                }
                b.truncate(n as usize);
                if crc32(&b[4..]) != u32::from_le_bytes(b[..4].try_into().unwrap()) {
                    return if right { break } else { Err(Why::Wrong) };
                }
                right = true;
                (pos + 16 + n.div_ceil(16) * 16, b)
            }
            None => {
                let head = read_at(&mut f, pos, 7)?;
                let mut c = Cur(head.get(4..).unwrap_or_default());
                let Ok(size) = c.vint() else { break };
                let n = (head.len() as u64 - c.0.len() as u64).saturating_add(size);
                let b = if n > 4 << 20 { Vec::new() } else { read_at(&mut f, pos, n)? };
                if b.len() as u64 != n || n < 6 || crc32(&b[4..]) != u32::from_le_bytes(b[..4].try_into().unwrap()) {
                    // Damaged: libarchive says what it thinks of the rest.
                    u.push(total - pos, Src::File(pos))?;
                    break;
                }
                (pos + n, b)
            }
        };
        let mut c = Cur(&whole[4..]);
        c.vint()?;
        let (kind, flags) = (c.vint()?, c.vint()?);
        let extra = if flags & 1 != 0 { c.vint()? } else { 0 };
        let data = if flags & 2 != 0 { c.vint()? } else { 0 };
        let next = start.checked_add(data).ok_or_else(damaged)?;
        if extra > c.0.len() as u64 {
            return Err(damaged());
        }
        let (fields, extra) = c.0.split_at(c.0.len() - extra as usize);
        match kind {
            // The headers from here on are encrypted.
            4 => {
                if pw.is_none() {
                    return Err(Why::Locked);
                }
                let (key, _, _, no) = crypt5(&mut Cur(fields), &mut keys, false)?;
                if no {
                    return Err(Why::Wrong);
                }
                any = true;
                names = Some(key);
            }
            // The main header, without where its comment and quick list are (they're left out).
            1 => {
                let mut b = Vec::new();
                put_vint(&mut b, 1);
                put_vint(&mut b, flags & !3);
                b.extend_from_slice(fields);
                u.push_bytes(block5(&b))?;
            }
            2 => {
                let mut crypt = None;
                let mut kept = Vec::new();
                let mut e = Cur(extra);
                while !e.0.is_empty() {
                    let before = e.0;
                    let n = e.vint()?;
                    let mut r = Cur(e.take(n)?);
                    let record = &before[..before.len() - e.0.len()];
                    match r.vint()? {
                        1 => crypt = Some(r),
                        kind => kept.push((kind, record)),
                    }
                }
                let Some(mut r) = crypt else {
                    u.push_bytes(whole)?;
                    u.push(data, Src::File(start))?;
                    u.sums.push(None);
                    pos = next;
                    continue;
                };
                any = true;
                if pw.is_none() {
                    return Err(Why::Locked);
                }
                let (key, iv, how, no) = crypt5(&mut r, &mut keys, true)?;
                if no {
                    // Another password than the rest: it stays locked.
                    wrong = true;
                    u.push_bytes(whole)?;
                    u.push(data, Src::File(start))?;
                    u.sums.push(None);
                    pos = next;
                    continue;
                }
                right = true;
                let mixed = how & 2 != 0;
                let mut c = Cur(fields);
                let (fflags, size, attrs) = (c.vint()?, c.vint()?, c.vint()?);
                let time = if fflags & 2 != 0 { c.take(4)? } else { &[] };
                let crc = if fflags & 4 != 0 { Some(c.u32()?) } else { None };
                let packing = Cur(c.0).vint()?;
                let len = if packing >> 7 & 7 == 0 {
                    if flags & 0x18 == 0 { size.min(data) } else { data }
                } else {
                    end5(&mut f, start, &key.aes, &iv, data)
                };
                let mut extra = Vec::new();
                for (_, r) in kept.iter().filter(|(k, _)| !(mixed && *k == 2)) {
                    extra.extend_from_slice(r);
                }
                let mut b = Vec::new();
                put_vint(&mut b, 2);
                put_vint(&mut b, flags & !1 | !extra.is_empty() as u64);
                if !extra.is_empty() {
                    put_vint(&mut b, extra.len() as u64);
                }
                if flags & 2 != 0 {
                    put_vint(&mut b, len);
                }
                put_vint(&mut b, if mixed { fflags & !4 } else { fflags });
                put_vint(&mut b, size);
                put_vint(&mut b, attrs);
                b.extend_from_slice(time);
                if let Some(crc) = crc.filter(|_| !mixed) {
                    b.extend_from_slice(&crc.to_le_bytes());
                }
                b.extend_from_slice(c.0);
                b.extend_from_slice(&extra);
                u.push_bytes(block5(&b))?;
                u.push(len, Src::Aes(start, key.aes.clone(), iv))?;
                u.sums.push(crc.filter(|_| mixed).map(|crc| Sum { crc, key: key.sum }));
            }
            // Comments, recovery records and the quick list.
            3 => {}
            5 => {
                u.push_bytes(whole)?;
                break;
            }
            _ => {
                u.push_bytes(whole)?;
                u.push(data, Src::File(start))?;
            }
        }
        pos = next;
    }
    if wrong && !right {
        return Err(Why::Wrong);
    }
    Ok((any && pw.is_some()).then_some(u))
}

// --- RAR 3 and 4 ---------------------------------------------------------------------------------------------

struct Keys4 {
    pw: Vec<u8>,
    known: HashMap<Vec<u8>, (Rc<Aes>, [u8; 16])>,
}

impl Keys4 {
    fn of(&mut self, salt: &[u8]) -> Res<(Rc<Aes>, [u8; 16])> {
        if let Some(k) = self.known.get(salt) {
            return Ok(k.clone());
        }
        let (key, iv) = key4(&self.pw, salt);
        let k = (Rc::new(Aes::new(&key)?), iv);
        self.known.insert(salt.to_vec(), k.clone());
        Ok(k)
    }
}

/// RAR 3's key and vector: SHA-1 over the password and salt 262,144 times, each with its number.
fn key4(pw: &[u8], salt: &[u8]) -> ([u8; 16], [u8; 16]) {
    const ROUNDS: u32 = 0x40000;
    let mut seed = pw.to_vec();
    seed.extend_from_slice(salt);
    let h = Hash::new(BCRYPT_SHA1_ALG_HANDLE);
    let mut iv = [0u8; 16];
    let mut fed = 0usize;
    let mut b = Vec::new();
    for i in 0..ROUNDS {
        b.extend_from_slice(&seed);
        if seed.len() > 64 {
            muddle(&mut seed, fed % 64);
        }
        b.extend_from_slice(&i.to_le_bytes()[..3]);
        fed += seed.len() + 3;
        if i % (ROUNDS / 16) == 0 {
            h.add(&b);
            b.clear();
            iv[(i / (ROUNDS / 16)) as usize] = h.so_far::<20>()[19];
        } else if b.len() > 1 << 15 {
            h.add(&b);
            b.clear();
        }
    }
    h.add(&b);
    let d: [u8; 20] = h.finish();
    let mut key = [0u8; 16];
    for (to, from) in key.chunks_exact_mut(4).zip(d.chunks_exact(4)) {
        to.copy_from_slice(&[from[3], from[2], from[1], from[0]]);
    }
    (key, iv)
}

/// A mistake in RAR 3's SHA-1 that its archives depend on: a whole block hashed straight from the password's own buffer
/// (a long password: over 28 characters) is left there as the hash's working words. `at`: how full the hash's block was.
fn muddle(seed: &mut [u8], at: usize) {
    let mut from = 64 - at;
    while from + 64 <= seed.len() {
        let block = &mut seed[from..from + 64];
        let mut w = [0u32; 16];
        for (w, b) in w.iter_mut().zip(block.chunks_exact(4)) {
            *w = u32::from_be_bytes(b.try_into().unwrap());
        }
        for t in 16..80 {
            w[t & 15] = (w[(t - 3) & 15] ^ w[(t - 8) & 15] ^ w[(t - 14) & 15] ^ w[(t - 16) & 15]).rotate_left(1);
        }
        for (b, w) in block.chunks_exact_mut(4).zip(w) {
            b.copy_from_slice(&w.to_le_bytes());
        }
        from += 64;
    }
}

fn rar4(mut f: File, pw: Option<&str>) -> Res<Option<Unlocked>> {
    let total = f.metadata()?.len();
    let mut keys = Keys4 { pw: utf16le(&pw.unwrap_or_default().chars().take(127).collect::<String>()), known: HashMap::new() };
    let mut u = Unlocked::new(f.try_clone()?);
    u.push_bytes(b"Rar!\x1A\x07\x00".to_vec())?;
    let word = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let long = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let fix = |b: &mut Vec<u8>| {
        let (n, flags_at) = (b.len() as u16, 5);
        b[flags_at..flags_at + 2].copy_from_slice(&n.to_le_bytes());
        let crc = crc32(&b[2..]) as u16;
        b[..2].copy_from_slice(&crc.to_le_bytes());
    };
    let (mut names, mut any, mut read) = (false, false, false);
    let mut pos = 7u64;
    while pos + 7 <= total {
        let (start, mut b) = if names {
            let salt = read_at(&mut f, pos, 8)?;
            let (key, iv) = keys.of(&salt)?;
            let first = decrypt_at(&mut f, pos + 8, &key, &iv, 0, 16)?;
            if first.len() < 16 {
                break;
            }
            let n = word(&first, 5) as u64;
            let mut b = if n < 7 { Vec::new() } else { decrypt_at(&mut f, pos + 8, &key, &iv, 0, n)? };
            b.truncate(n as usize);
            if (b.len() as u64) < n || n < 7 || crc32(&b[2..]) as u16 != word(&b, 0) {
                return if read { break } else { Err(Why::Wrong) };
            }
            read = true;
            (pos + 8 + n.div_ceil(16) * 16, b)
        } else {
            let first = read_at(&mut f, pos, 7)?;
            let n = word(&first, 5) as u64;
            let b = read_at(&mut f, pos, n)?;
            if n < 7 || (b.len() as u64) < n {
                u.push(total - pos, Src::File(pos))?;
                break;
            }
            (pos + n, b)
        };
        let (kind, flags) = (b[2], word(&b, 3));
        let file = matches!(kind, 0x74 | 0x7A);
        if file && b.len() < 32 {
            return Err(damaged());
        }
        let mut data = if (file || flags & 0x8000 != 0) && b.len() >= 11 { long(&b, 7) as u64 } else { 0 };
        let big = file && flags & 0x100 != 0;
        if big {
            if b.len() < 40 {
                return Err(damaged());
            }
            data |= (long(&b, 32) as u64) << 32;
        }
        let next = start.checked_add(data).ok_or_else(damaged)?;
        match kind {
            0x73 => {
                if flags & 0x80 != 0 {
                    if pw.is_none() {
                        return Err(Why::Locked);
                    }
                    any = true;
                    names = true;
                    b[3..5].copy_from_slice(&(flags & !0x80).to_le_bytes());
                    fix(&mut b);
                }
                u.push_bytes(b)?;
            }
            0x74 if flags & 4 != 0 => {
                any = true;
                if pw.is_none() {
                    return Err(Why::Locked);
                }
                // (RAR 2's own ciphers, from before it used AES.)
                if b[24] < 29 {
                    return Err(Why::Other("it's encrypted in a way Looker can't read".into()));
                }
                u.unsure.push(true);
                let salt_at = if big { 40 } else { 32 } + word(&b, 26) as usize;
                let mut salt = Vec::new();
                if flags & 0x400 != 0 {
                    if b.len() < salt_at + 8 {
                        return Err(damaged());
                    }
                    salt = b.drain(salt_at..salt_at + 8).collect();
                }
                let (key, iv) = keys.of(&salt)?;
                let size = long(&b, 11) as u64 | if big { (long(&b, 36) as u64) << 32 } else { 0 };
                // (Stored as it is, and all in this volume: without the padding.)
                let len = if b[25] == 0x30 && flags & 3 == 0 { size.min(data) } else { data };
                b[7..11].copy_from_slice(&(len as u32).to_le_bytes());
                if big {
                    b[32..36].copy_from_slice(&((len >> 32) as u32).to_le_bytes());
                }
                b[3..5].copy_from_slice(&(flags & !0x404).to_le_bytes());
                fix(&mut b);
                u.push_bytes(b)?;
                u.push(len, Src::Aes(start, key, iv))?;
            }
            // Comments and recovery records.
            0x75..=0x7A => {}
            _ => {
                if kind == 0x74 {
                    u.unsure.push(false);
                }
                u.push_bytes(b)?;
                u.push(data, Src::File(start))?;
                if kind == 0x7B {
                    break;
                }
            }
        }
        pos = next;
    }
    Ok((any && pw.is_some()).then_some(u))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_go_round() {
        for v in [0, 1, 0x7F, 0x80, 0x3FFF, 0x4000, 0xFFFF_FFFF, u64::MAX] {
            let (mut a, mut b) = (Vec::new(), Vec::new());
            put_num(&mut a, v);
            put_vint(&mut b, v);
            assert_eq!(Cur(&a).num().unwrap(), v);
            assert_eq!(Cur(&b).vint().unwrap(), v);
        }
        // As 7-Zip writes them: two bytes, three.
        assert_eq!(Cur(&[0x81, 0x23]).num().unwrap(), 0x123);
        assert_eq!(Cur(&[0xC1, 0x45, 0x23]).num().unwrap(), 0x12345);
    }

    /// The published AES-128 CBC example (NIST SP 800-38A, F.2.2), whole and from its second block.
    #[test]
    fn decrypts_from_anywhere() {
        let hex = |s: &str| (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect::<Vec<u8>>();
        let key = Aes::new(&hex("2b7e151628aed2a6abf7158809cf4f3c")).unwrap();
        let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let secret = hex("7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2");
        let plain = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        let p = std::env::temp_dir().join(format!("looker-unlock-{}.bin", std::process::id()));
        std::fs::write(&p, &secret).unwrap();
        let mut f = File::open(&p).unwrap();
        assert_eq!(decrypt_at(&mut f, 0, &key, &iv, 0, 32).unwrap(), plain);
        assert_eq!(decrypt_at(&mut f, 0, &key, &iv, 16, 3).unwrap(), plain[16..]);
        let mut u = Unlocked::new(f);
        u.push_bytes(vec![9, 9]).unwrap();
        u.push(30, Src::Aes(0, Rc::new(key), iv)).unwrap();
        for from in [0u64, 2, 7, 19, 31] {
            u.pos = from;
            let mut got = Vec::new();
            loop {
                u.fill().unwrap();
                if u.buf.is_empty() {
                    break;
                }
                got.extend_from_slice(&u.buf);
            }
            let whole: Vec<u8> = [9, 9].iter().chain(&plain[..30]).copied().collect();
            assert_eq!(got, whole[from as usize..]);
        }
        drop(u);
        let _ = std::fs::remove_file(&p);
    }

    fn temp(name: &str, b: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("looker-unlock-{name}-{}.bin", std::process::id()));
        std::fs::write(&p, b).unwrap();
        p
    }

    /// An archive cut off in the middle: what's past its end reads as nothing, wherever it's read from.
    #[test]
    fn reads_past_a_cut_off_end() {
        let p = temp("cut", &[7; 40]);
        let mut u = Unlocked::new(File::open(&p).unwrap());
        u.push(1000, Src::Aes(0, Rc::new(Aes::new(&[1; 16]).unwrap()), [0; 16])).unwrap();
        for (at, n) in [(0, 32), (5, 27), (31, 1), (32, 0), (37, 0), (45, 0)] {
            u.pos = at;
            u.fill().unwrap();
            assert_eq!(u.buf.len(), n, "{at}");
        }
        for at in 48..1000 {
            u.pos = at;
            assert!(u.fill().is_err() || u.buf.is_empty(), "{at}");
        }
        drop(u);
        let _ = std::fs::remove_file(p);
    }

    /// Sizes that add up to more than a file can be are damage, not a number that starts again from nothing.
    #[test]
    fn refuses_impossible_sizes() {
        let p = temp("sizes", b"x");
        let mut u = Unlocked::new(File::open(&p).unwrap());
        u.push(1 << 62, Src::File(0)).unwrap();
        assert!(u.push(1 << 62, Src::File(0)).is_err());
        assert!(u.push(u64::MAX, Src::File(0)).is_err());
        assert_eq!(unsafe { Unlocked::seek_cb(std::ptr::null_mut(), &mut u as *mut _ as *mut c_void, i64::MAX, 2) }, 1 << 62);
        drop(u);
        let _ = std::fs::remove_file(p);
    }

    /// RAR 5 headers, encrypted, whose size is far too large (or so large that it comes round to a few bytes).
    #[test]
    fn refuses_impossible_header_sizes() {
        let salt = [3u8; 16];
        let key = Keys5 { pw: b"pw".to_vec(), rounds: 0, known: HashMap::new() }.of(0, salt).unwrap();
        for size in [0, 1, 1 << 30, u64::MAX, u64::MAX - 9, u64::MAX - 12, u64::MAX - 13] {
            let mut b = b"Rar!\x1A\x07\x01\x00".to_vec();
            // The header that says the rest are encrypted: no check value, 2^0 rounds.
            let mut body = vec![4, 0, 0, 0, 0];
            body.extend_from_slice(&salt);
            b.extend_from_slice(&block5(&body));
            // One block that decrypts to what's wanted: zeros, with the vector that makes it so.
            let mut want = vec![0u8; 4];
            put_vint(&mut want, size);
            want.resize(16, 0);
            let zeros = key.aes.decrypt(&[0; 16], &[0; 16]).unwrap();
            b.extend(zeros.iter().zip(&want).map(|(a, b)| a ^ b));
            b.extend_from_slice(&[0; 64]);
            let p = temp("head", &b);
            assert_eq!(open(&p, Some("pw")).err(), Some(Why::Wrong), "{size}");
            let _ = std::fs::remove_file(p);
        }
    }

    /// Made-up archives can't ask for hours of hashing.
    #[test]
    fn stops_at_too_many_rounds() {
        let mut k = Keys7 { pw: Vec::new(), rounds: MOST_ROUNDS - 10, known: HashMap::new() };
        assert!(k.of(&[3]).is_ok());
        assert!(k.of(&[4]).is_err_and(|e| matches!(e, Why::Other(_))));
        let mut k = Keys5 { pw: Vec::new(), rounds: MOST_ROUNDS - 10, known: HashMap::new() };
        assert!(k.of(1, [0; 16]).is_ok());
        assert!(k.of(1, [0; 16]).is_ok(), "the same salt again costs nothing");
        assert!(k.of(1, [1; 16]).is_err());
        assert!(k.of(25, [2; 16]).is_err());
    }

    /// The end of a RAR 5 file's data, over blocks of all sizes; and soon enough when it's made of millions of tiny ones.
    #[test]
    fn finds_where_packed_data_ends() {
        use windows::Win32::Security::Cryptography::BCryptEncrypt;
        let key = Aes::new(&[5; 32]).unwrap();
        let block = |size: usize, last: bool| {
            let n = if size > 0xFFFF { 3 } else if size > 0xFF { 2 } else { 1 };
            let flags = (n as u8 - 1) << 3 | if last { 0x40 } else { 0 };
            let bytes = &(size as u32).to_le_bytes()[..n];
            let mut b = vec![flags, bytes.iter().fold(0x5A ^ flags, |a, b| a ^ b)];
            b.extend_from_slice(bytes);
            b.resize(b.len() + size, 0xEE);
            b
        };
        let many = vec![0; 2_000_000];
        for sizes in [&[10usize, 5000, 0, 4090, 4086, 1, 70_000, 11, 4096, 12][..], &[3], &many] {
            let mut plain: Vec<u8> = sizes.iter().enumerate().flat_map(|(i, n)| block(*n, i + 1 == sizes.len())).collect();
            let end = plain.len() as u64;
            plain.resize(plain.len().div_ceil(16) * 16, 0);
            let (mut secret, mut iv, mut n) = (vec![0u8; plain.len()], [8u8; 16], 0);
            unsafe { BCryptEncrypt(key.0, Some(&plain), None, Some(&mut iv), Some(&mut secret), &mut n, BCRYPT_FLAGS(0)) }.ok().unwrap();
            let p = temp("end", &[&b"before"[..], &secret].concat());
            let mut f = File::open(&p).unwrap();
            let t = std::time::Instant::now();
            assert_eq!(end5(&mut f, 6, &key, &[8; 16], plain.len() as u64), end);
            assert!(t.elapsed().as_secs() < 5);
            drop(f);
            let _ = std::fs::remove_file(p);
        }
    }
}
