use std::path::PathBuf;

fn main() {
    let mut resolve = wit_parser::Resolve::new();
    for source in ["../../wit/wamn-node", "../../wit/wamn-event"] {
        println!("cargo:rerun-if-changed={source}");
        resolve.push_dir(source).expect("read platform contract");
    }
    let package = resolve
        .push_str(
            "reference.wit",
            r"
        package wamn:reference;
        interface handler {
            use wamn:event/event@0.1.0.{event-input};
            use wamn:node/types@0.2.0.{node-error};
            run: async func(input: event-input) -> result<_, node-error>;
        }
        world node {
            export wamn:node/handler@0.2.0;
            export handler;
        }
    ",
        )
        .expect("read operation signatures");
    let world = resolve
        .select_world(&[package], Some("node"))
        .expect("resolve node world");
    let mut module =
        wit_component::dummy_module(&resolve, world, wit_parser::ManglingAndAbi::Standard32);
    wit_component::embed_component_metadata(
        &mut module,
        &resolve,
        world,
        wit_component::StringEncoding::UTF8,
    )
    .expect("embed node contract");
    let bytes = wit_component::ComponentEncoder::default()
        .module(&module)
        .expect("read reference module")
        .validate(true)
        .encode()
        .expect("encode node reference");
    let output = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    std::fs::write(output.join("node-contract.wasm"), bytes).expect("write node reference");
}
