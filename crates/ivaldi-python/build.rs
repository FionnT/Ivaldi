/// Build-script entry point: emits the linker arguments pyo3 needs for the extension module.
fn main() {
    pyo3_build_config::add_extension_module_link_args();
}
