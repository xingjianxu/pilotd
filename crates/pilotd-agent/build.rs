#[path = "../build_metadata.rs"]
mod build_metadata;

fn main() {
    build_metadata::emit();
}
