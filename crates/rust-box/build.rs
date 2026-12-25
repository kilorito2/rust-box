//! Puts the icon, the version and the manifest inside the Windows program.

use std::error::Error;
use std::path::Path;
use std::{env, fs};

use rustbox_logo::{RUST, draw, tile};

const NAME: &str = "Rust Box";
/// The sizes Windows asks for at the usual screen scales.
const SIZES: [usize; 8] = [256, 64, 48, 40, 32, 24, 20, 16];

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed=build.rs");
    // The system the program is for, which may not be the one that builds it.
    if env::var("CARGO_CFG_TARGET_OS")? != "windows" {
        return Ok(());
    }
    let out = env::var("OUT_DIR")?;
    let (icon, manifest_file) = (Path::new(&out).join("RustBox.ico"), Path::new(&out).join("RustBox.manifest"));
    fs::write(&icon, ico())?;
    fs::write(&manifest_file, manifest())?;
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_language(0x0409)
        .set_icon_with_id(text(&icon)?, "APP") // the name the windows look for
        .set_manifest_file(text(&manifest_file)?)
        .set("FileDescription", NAME)
        .set("ProductName", NAME)
        .set("CompanyName", NAME)
        .set("LegalCopyright", "Open source, MIT License")
        .set("InternalName", "RustBox")
        .set("OriginalFilename", "RustBox.exe");
    Ok(resource.compile()?)
}

fn text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| format!("{} isn't valid text", path.display()))
}

/// Builds an .ico file with uncompressed 32-bit images.
fn ico() -> Vec<u8> {
    let (mut index, mut data) = (Vec::new(), Vec::new());
    for n in [0, 1, SIZES.len() as u16] {
        index.extend(n.to_le_bytes());
    }
    for size in SIZES {
        let mask = size.div_ceil(32) * 4 * size;
        let pixels = size * size * 4;
        let start = 6 + 16 * SIZES.len() + data.len();
        let side = size as u8; // 256 is written as 0
        index.extend([side, side, 0, 0, 1, 0, 32, 0]); // no palette, one plane, 32 bits
        for n in [40 + pixels + mask, start] {
            index.extend((n as u32).to_le_bytes());
        }
        // The header counts the height twice: the image and its mask.
        for n in [40, size, 2 * size, 1 | 32 << 16, 0, pixels, 0, 0, 0, 0] {
            data.extend((n as u32).to_le_bytes());
        }
        let image = draw(size, 8, |x, y| tile(x, y, &RUST));
        for row in image.chunks_exact(size * 4).rev() {
            data.extend(row.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]));
        }
        data.resize(data.len() + mask, 0);
    }
    index.extend(data);
    index
}

/// Tells Windows what the program knows how to do: today's controls, the real size of
/// each screen and long paths. It never asks for administrator rights.
fn manifest() -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="RustBox" version="{version}.0" processorArchitecture="*"/>
  <description>{NAME}</description>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">permonitorv2,system</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#
    )
}
