// Litecoin Core's secp256k1-zkp (depend/secp256k1-zkp), compiled in one unit (csrc/mwzkp.c) with
// the modules libmw uses and every public name renamed (csrc/prefix.h). See ARCADE.md.
fn main() {
    let mut b = cc::Build::new();
    b.include("csrc")
        .include("depend/secp256k1-zkp")
        .include("depend/secp256k1-zkp/src")
        .include("depend/secp256k1-zkp/include")
        // Portable field and scalar code (no __int128, no assembly), as libmw builds without GMP.
        .define("USE_NUM_NONE", "1")
        .define("USE_FIELD_INV_BUILTIN", "1")
        .define("USE_SCALAR_INV_BUILTIN", "1")
        .define("USE_FIELD_10X26", "1")
        .define("USE_SCALAR_8X32", "1")
        .define("ENABLE_MODULE_GENERATOR", "1")
        .define("ENABLE_MODULE_COMMITMENT", "1")
        .define("ENABLE_MODULE_BULLETPROOF", "1")
        .define("ENABLE_MODULE_AGGSIG", "1")
        // Schnorr signatures read their keys with the extrakeys module (secp256k1_xonly_pubkey_load);
        // without it GCC only warns, while clang and MSVC refuse.
        .define("ENABLE_MODULE_EXTRAKEYS", "1")
        .define("ENABLE_MODULE_SCHNORRSIG", "1")
        // Any undeclared function is an error everywhere, as clang already makes it.
        .flag_if_supported("-Werror=implicit-function-declaration")
        .flag_if_supported("-Wno-unused-function")
        .flag_if_supported("-Wno-unused-parameter")
        .flag_if_supported("-Wno-sign-compare")
        .warnings(false)
        .file("csrc/mwzkp.c");
    if std::env::var("CARGO_CFG_TARGET_ENDIAN").as_deref() == Ok("big") {
        b.define("WORDS_BIGENDIAN", "1");
    }
    b.compile("mwzkp");
    println!("cargo:rerun-if-changed=csrc");
    println!("cargo:rerun-if-changed=depend");
}
