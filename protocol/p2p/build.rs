use heck::{ToSnakeCase, ToUpperCamelCase};
use prost::Message;
use prost_types::{
    FieldDescriptorProto, FileDescriptorSet,
    field_descriptor_proto::{Label, Type},
};
use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

const PROTO_FILES: [&str; 2] = ["./proto/messages.proto", "./proto/p2p.proto"];

fn main() {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let descriptors = compile_protos(&out_dir);

    fs::write(out_dir.join("p2p_message_sizes.rs"), generate_message_sizes(&descriptors)).unwrap();
    fs::write(out_dir.join("p2p_message_storage.rs"), generate_message_storage(&descriptors)).unwrap();

    for file in PROTO_FILES {
        println!("cargo:rerun-if-changed={file}");
    }
}

fn compile_protos(out_dir: &Path) -> FileDescriptorSet {
    let descriptor_path = out_dir.join("protowire_descriptor.bin");
    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .codec_path("crate::codec::P2pCodec")
        .file_descriptor_set_path(&descriptor_path)
        .compile_protos(&PROTO_FILES[..1], &["./proto"])
        .unwrap_or_else(|e| panic!("protobuf compilation failed, error: {e}"));

    FileDescriptorSet::decode(fs::read(descriptor_path).unwrap().as_slice()).unwrap()
}

/// Map protobuf message names to the sizes of their generated Rust structs.
fn generate_message_sizes(descriptors: &FileDescriptorSet) -> String {
    let mut sizes = String::from("pub(super) fn generated_message_size(name: &str) -> Option<usize> {\n    match name {\n");
    for file in &descriptors.file {
        let package = file.package.as_deref().unwrap_or_default();
        for message in &file.message_type {
            assert!(message.nested_type.is_empty(), "nested P2P message needs a generated size mapping");
            let name = message.name.as_ref().unwrap();
            writeln!(
                sizes,
                "        \".{package}.{name}\" => Some(std::mem::size_of::<crate::pb::{}>()),",
                name.to_upper_camel_case()
            )
            .unwrap();
        }
    }
    sizes.push_str("        _ => None,\n    }\n}\n");
    sizes
}

/// Generate a direct Rust-value memory estimator for each protobuf message.
fn generate_message_storage(descriptors: &FileDescriptorSet) -> String {
    let mut sizes = String::from("trait MessageHeapSize { fn heap_bytes(&self) -> usize; }\n");
    for file in &descriptors.file {
        for message in &file.message_type {
            let name = message.name.as_ref().unwrap();
            let rust_name = name.to_upper_camel_case();
            writeln!(sizes, "impl MessageHeapSize for crate::pb::{rust_name} {{\n    fn heap_bytes(&self) -> usize {{\n        #[allow(unused_mut)]\n        let mut bytes = 0usize;").unwrap();
            for field in &message.field {
                write_message_storage_field(&mut sizes, name, field);
            }
            sizes.push_str("        bytes\n    }\n}\n");
        }
    }
    sizes.push_str("pub(crate) fn message_storage_bytes(msg: &crate::pb::KaspadMessage) -> usize { std::mem::size_of_val(msg).saturating_add(msg.heap_bytes()) }\n");
    sizes
}

/// Append the allocation charge for one generated Rust field.
fn write_message_storage_field(sizes: &mut String, message_name: &str, field: &FieldDescriptorProto) {
    let field_name = field.name.as_ref().unwrap().to_snake_case();
    if field.oneof_index.is_some() {
        let variant = field.name.as_ref().unwrap().to_upper_camel_case();
        if message_name != "KaspadMessage" || field.r#type() != Type::Message {
            panic!("unsupported P2P oneof field");
        }
        writeln!(sizes, "        if let Some(crate::pb::kaspad_message::Payload::{variant}(value)) = &self.payload {{ bytes = bytes.saturating_add(value.heap_bytes()); }}").unwrap();
        return;
    }

    let access = format!("self.{field_name}");
    match (field.r#type(), field.label() == Label::Repeated) {
        (Type::Message, true) => {
            let child = field.type_name.as_ref().unwrap().rsplit('.').next().unwrap().to_upper_camel_case();
            writeln!(
                sizes,
                "        bytes = bytes.saturating_add({access}.capacity().saturating_mul(std::mem::size_of::<crate::pb::{child}>()));"
            )
            .unwrap();
            writeln!(sizes, "        for value in &{access} {{ bytes = bytes.saturating_add(value.heap_bytes()); }}").unwrap();
        }
        (Type::Message, false) => {
            writeln!(sizes, "        if let Some(value) = &{access} {{ bytes = bytes.saturating_add(value.heap_bytes()); }}").unwrap();
        }
        (Type::Bytes | Type::String, false) => {
            writeln!(sizes, "        bytes = bytes.saturating_add({access}.capacity());").unwrap();
        }
        (Type::Bytes | Type::String, true) => panic!("repeated P2P bytes/string needs a message storage mapping"),
        (_, true) => {
            let size = match field.r#type() {
                Type::Double | Type::Fixed64 | Type::Sfixed64 | Type::Int64 | Type::Uint64 | Type::Sint64 => 8,
                Type::Float | Type::Fixed32 | Type::Sfixed32 | Type::Int32 | Type::Uint32 | Type::Sint32 | Type::Enum => 4,
                Type::Bool => 1,
                Type::Group => panic!("unsupported P2P group field"),
                _ => panic!("unsupported repeated P2P field"),
            };
            writeln!(sizes, "        bytes = bytes.saturating_add({access}.capacity().saturating_mul({size}));").unwrap();
        }
        _ => {}
    }
}
