fn main() {
    let proto_root = "../../proto";
    let file = "../../proto/ncompute/v1/peer.proto";
    println!("cargo:rerun-if-changed={file}");
    prost_build::Config::new()
        .compile_protos(&[file], &[proto_root])
        .expect("compiling ncompute.v1 protobuf (is protoc installed? set PROTOC)");
}
