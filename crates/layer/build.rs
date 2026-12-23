//! Compila os compute shaders (GLSL -> SPIR-V) com o glslc.
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("shaders");
    let glslc = env::var("GLSLC").unwrap_or_else(|_| "glslc".into());
    println!("cargo:rerun-if-env-changed=GLSLC");
    println!("cargo:rerun-if-changed=shaders");

    let jobs: &[(&str, &str, &[&str])] = &[
        ("luma.comp", "luma.spv", &[]),
        ("down.comp", "down.spv", &[]),
        ("me.comp", "me.spv", &[]),
        ("text.comp", "text.spv", &[]),
        ("gsad.comp", "gsad.spv", &[]),
        ("gpick.comp", "gpick.spv", &[]),
        ("tiles.comp", "tiles.spv", &[]),
        ("camacc.comp", "camacc.spv", &[]),
        ("camsolve.comp", "camsolve.spv", &[]),
        ("camstatic.comp", "camstatic.spv", &[]),
        ("camsplat.comp", "camsplat.spv", &[]),
        ("campred.comp", "campred.spv", &[]),
        ("camphoto.comp", "camphoto.spv", &[]),
        ("depth.comp", "depth_ms.spv", &["-DMS"]),
        ("depth.comp", "depth_1x.spv", &[]),
        ("interp.comp", "interp_rgba8.spv", &["-DOUT_FMT=rgba8"]),
        ("interp.comp", "interp_rgb10a2.spv", &["-DOUT_FMT=rgb10_a2"]),
        ("interp.comp", "interp_rgba16f.spv", &["-DOUT_FMT=rgba16f"]),
    ];
    for (src, dst, defs) in jobs {
        let status = Command::new(&glslc)
            .args(["-O", "--target-env=vulkan1.1", "-fshader-stage=compute"])
            .args(*defs)
            .arg(dir.join(src))
            .arg("-o")
            .arg(out.join(dst))
            .status()
            .unwrap_or_else(|e| {
                panic!("não consegui executar {glslc}: {e} (instale shaderc ou defina GLSLC)")
            });
        assert!(status.success(), "glslc falhou em {src}");
    }
}
