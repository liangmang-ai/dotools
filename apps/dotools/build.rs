#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use image::{
        ExtendedColorType,
        codecs::ico::{IcoEncoder, IcoFrame},
        imageops::FilterType,
    };
    use std::{env, fs, path::PathBuf};

    if env::var("CARGO_CFG_TARGET_OS")? != "windows" {
        return Ok(());
    }
    let source = "../../docs/assets/dotools-icon.png";
    println!("cargo:rerun-if-changed={source}");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo build directory"));
    let icon = image::open(source)?;
    let mut frames = Vec::new();
    for size in [16, 24, 32, 48, 64, 128, 256] {
        let pixels = icon
            .resize_exact(size, size, FilterType::Lanczos3)
            .to_rgba8();
        frames.push(IcoFrame::as_png(
            &pixels,
            size,
            size,
            ExtendedColorType::Rgba8,
        )?);
    }
    IcoEncoder::new(fs::File::create(out.join("dotools.ico"))?).encode_images(&frames)?;
    let resource = out.join("dotools-icon.rc");
    fs::write(&resource, "1 ICON \"dotools.ico\"\n")?;
    embed_resource::compile_for(
        resource,
        ["dotools", "dotools-plugin-worker"],
        embed_resource::ParamsIncludeDirs([out]),
    )
    .manifest_required()
    .expect("failed to embed the DoTools Windows icon");
    Ok(())
}
