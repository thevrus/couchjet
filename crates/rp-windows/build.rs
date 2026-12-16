fn main() {
    #[cfg(feature = "window")]
    slint_build::compile("ui/library.slint").unwrap();
}
