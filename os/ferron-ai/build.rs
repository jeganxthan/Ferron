// Inventory only. Adding an IPC variant never grants permission to execute it.
fn main() {
    let path = "../../crates/compositor/ferron-ipc/src/lib.rs";
    println!("cargo:rerun-if-changed={path}");
    let file = syn::parse_file(&std::fs::read_to_string(path).unwrap()).unwrap();
    let actions = file
        .items
        .into_iter()
        .find_map(|item| match item {
            syn::Item::Enum(e) if e.ident == "Action" => Some(e.variants),
            _ => None,
        })
        .expect("Ferron IPC Action enum");
    let names: Vec<_> = actions.iter().map(|v| v.ident.to_string()).collect();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("ipc.rs"), format!("&{names:?}")).unwrap();
}
