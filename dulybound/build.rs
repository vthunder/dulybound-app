// include_dir! and include_str! embed these at compile time; on stable Rust a
// change to an embedded directory does not by itself rebuild the crate.
fn main() {
    for dir in ["templates", "static", "fixtures"] {
        println!("cargo:rerun-if-changed={dir}");
    }
}
