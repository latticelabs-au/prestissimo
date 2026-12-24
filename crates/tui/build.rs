//! Builds the program's icon images (`prestissimo.rc`) into `prestissimo.exe`.
//!
//! It uses rc.exe on Windows and llvm-rc under `cargo xwin` on the build machine. A failure stops
//! the build: a program without its icon is not what the Start menu shortcut expects.

fn main() {
    // embed-resource watches nothing itself, and naming any file here turns off cargo's default of
    // watching the whole package, so name every file the resource is made from.
    println!("cargo:rerun-if-changed=prestissimo.rc");
    println!("cargo:rerun-if-changed=../../assets/icon/prestissimo-dark-bg.ico");
    println!("cargo:rerun-if-changed=../../assets/icon/prestissimo-light-bg.ico");
    embed_resource::compile("prestissimo.rc", embed_resource::NONE)
        .manifest_required()
        .expect("compile prestissimo.rc, the program's icon images");
}
