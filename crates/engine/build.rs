//! Builds libdeflate from `vendor`.

fn main() {
    println!("cargo:rerun-if-changed=vendor");
    let mut build = cc::Build::new();
    for file in ["arm/cpu_features.c", "x86/cpu_features.c", "deflate_compress.c", "deflate_decompress.c", "utils.c"] {
        build.file(format!("vendor/libdeflate/lib/{file}"));
    }
    // Slow without optimisation, also in test builds
    build.include("vendor/libdeflate").warnings(false).opt_level(2);
    if build.get_compiler().is_like_msvc() {
        build.flag("/std:c11");
    }
    build.compile("zipwright_deflate");
}
