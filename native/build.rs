//! Looker's version is the package's (`<Identity Version>` in Package.appxmanifest, bumped each release), not
//! Cargo's: it's handed to the code as `LOOKER_VERSION`, without the revision (always 0, or a dev-mode stamp).

fn main() {
    println!("cargo:rerun-if-changed=Package.appxmanifest");
    let manifest = std::fs::read_to_string("Package.appxmanifest").expect("Package.appxmanifest");
    let identity = &manifest[manifest.find("<Identity").expect("<Identity")..];
    let at = identity.find("Version=\"").expect("Identity Version") + "Version=\"".len();
    let full = &identity[at..at + identity[at..].find('"').expect("closing quote")];
    let parts: Vec<&str> = full.split('.').collect();
    let shown = parts[..parts.len().min(3)].join(".");
    println!("cargo:rustc-env=LOOKER_VERSION={shown}");

    exe_icon();
    shaders();
}

#[link(name = "d3dcompiler_47", kind = "raw-dylib")]
unsafe extern "system" {
    fn D3DCompile(src: *const u8, len: usize, name: *const u8, defines: *const u8, include: *const u8, entry: *const u8, target: *const u8, flags1: u32, flags2: u32, code: *mut *mut Blob, errors: *mut *mut Blob) -> i32;
}

/// ID3DBlob: its size and pointer come after IUnknown's three.
#[repr(C)]
struct Blob {
    methods: *const [usize; 5],
}

fn blob(b: *const Blob) -> Vec<u8> {
    if b.is_null() {
        return Vec::new();
    }
    unsafe {
        let m = &*(*b).methods;
        let at: extern "system" fn(*const Blob) -> *const u8 = std::mem::transmute(m[3]);
        let len: extern "system" fn(*const Blob) -> usize = std::mem::transmute(m[4]);
        std::slice::from_raw_parts(at(b), len(b)).to_vec()
    }
}

/// The command palette's glass (src/lens.rs), compiled here so its first opening doesn't wait for the compiler.
fn shaders() {
    println!("cargo:rerun-if-changed=src/lens.hlsl");
    let src = std::fs::read("src/lens.hlsl").expect("src/lens.hlsl");
    let out = std::env::var("OUT_DIR").unwrap();
    for (entry, target) in [("vs", "vs_4_0"), ("ps", "ps_4_0"), ("to_srgb", "ps_4_0")] {
        let (e, t) = (format!("{entry}\0"), format!("{target}\0"));
        let (mut code, mut errors) = (std::ptr::null_mut(), std::ptr::null_mut());
        const OPTIMISE: u32 = 1 << 15; // D3DCOMPILE_OPTIMIZATION_LEVEL3
        let null = std::ptr::null();
        let r = unsafe { D3DCompile(src.as_ptr(), src.len(), null, null, null, e.as_ptr(), t.as_ptr(), OPTIMISE, 0, &mut code, &mut errors) };
        assert!(r >= 0, "lens.hlsl {entry}: {}", String::from_utf8_lossy(&blob(errors)));
        std::fs::write(std::path::Path::new(&out).join(format!("lens.{entry}")), blob(code)).unwrap();
    }
}

/// Puts `assets/AppIcon.ico` (made by `scripts/Generate-Logos.ps1`) into the exe as its icon resource. Explorer reads
/// the badge on video and document thumbnails from the exe named in a packaged desktop app's open command, not
/// from the package's logos: without this it drew Windows' blank program icon. Written as a `.res` straight to the
/// linker, so no resource compiler (rc.exe) is needed.
fn exe_icon() {
    println!("cargo:rerun-if-changed=assets/AppIcon.ico");
    let ico = std::fs::read("assets/AppIcon.ico").expect("assets/AppIcon.ico");
    let u16_at = |i: usize| u16::from_le_bytes([ico[i], ico[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([ico[i], ico[i + 1], ico[i + 2], ico[i + 3]]);
    assert!(u16_at(0) == 0 && u16_at(2) == 1, "AppIcon.ico isn't an icon file");
    let count = u16_at(4) as usize;

    // A .res is a run of entries (header + data, each DWORD-aligned), starting with an empty one.
    fn entry(res: &mut Vec<u8>, kind: u16, id: u16, flags: u16, data: &[u8]) {
        for v in [data.len() as u32, 32] {
            res.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0xFFFF, kind, 0xFFFF, id] {
            res.extend_from_slice(&u16::to_le_bytes(v));
        }
        res.extend_from_slice(&0u32.to_le_bytes()); // data version
        res.extend_from_slice(&flags.to_le_bytes());
        res.extend_from_slice(&0u16.to_le_bytes()); // language neutral
        res.extend_from_slice(&[0; 8]); // version, characteristics
        res.extend_from_slice(data);
        while res.len() % 4 != 0 {
            res.push(0);
        }
    }
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, &[]);
    // RT_GROUP_ICON: the .ico's directory with each image's file offset replaced by its RT_ICON id.
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let dir = 6 + 16 * i;
        let (size, offset) = (u32_at(dir + 8) as usize, u32_at(dir + 12) as usize);
        entry(&mut res, 3, i as u16 + 1, 0x1010, &ico[offset..offset + size]);
        group.extend_from_slice(&ico[dir..dir + 12]);
        group.extend_from_slice(&(i as u16 + 1).to_le_bytes());
    }
    entry(&mut res, 14, 1, 0x1030, &group);
    // RT_MANIFEST 1: paths past 260 characters (with LongPathsEnabled, on by default since Windows 11) reach the
    // Win32 file calls WIC, the shell and the codec DLLs make; Rust's std::fs already handles them itself.
    entry(&mut res, 24, 1, 0x1030, MANIFEST.as_bytes());

    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("looker-icon.res");
    std::fs::write(&path, res).expect("write looker-icon.res");
    // Every target, the tests too (they check long paths through the manifest).
    println!("cargo:rustc-link-arg={}", path.display());
}

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security>
  </trustInfo>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings><longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware></windowsSettings>
  </application>
</assembly>
"#;
