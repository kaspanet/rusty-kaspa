use crate::pb::KaspadMessage;
use bytes::Buf;
use prost::Message;
use prost_types::{
    FileDescriptorSet,
    field_descriptor_proto::{Label, Type},
};
use std::{collections::HashMap, mem::size_of, sync::LazyLock};
use tonic::{
    Status,
    codec::{Codec, DecodeBuf, Decoder},
};
use tonic_prost::ProstEncoder;

/// Budget for estimated Rust message storage and scanner bookkeeping.
/// It excludes spare Vec capacity and allocator overhead; tonic separately limits the decompressed protobuf buffer.
pub(crate) const P2P_MAX_ESTIMATED_DECODED_ALLOCATION_BYTES: usize = 110 * 1024 * 1024;
// Match prost's default recursion limit for nested messages and unknown fields.
const PROTOBUF_RECURSION_LIMIT: usize = 100;
const FILE_DESCRIPTOR_SET: &[u8] = tonic::include_file_descriptor_set!("protowire_descriptor");
static SCHEMAS: LazyLock<Schemas> = LazyLock::new(|| Schemas::new().expect("valid generated P2P descriptor"));

include!(concat!(env!("OUT_DIR"), "/p2p_message_sizes.rs"));

/// How a known protobuf field is represented on the wire and in Rust.
#[derive(Clone, Copy)]
enum Kind {
    Message(usize),
    Bytes,
    String,
    Varint(usize),
    Fixed(usize),
}

/// Metadata needed to scan one field without decoding its value.
#[derive(Clone, Copy)]
struct Field {
    /// Protobuf field number used to look up this field's schema.
    number: u32,
    /// Whether each occurrence contributes an element to a Rust vector.
    repeated: bool,
    /// Wire representation and Rust storage category of the field.
    kind: Kind,
}

/// Scan metadata for one generated protobuf message type.
struct Schema {
    /// Inline size of the generated Rust message struct, excluding owned heap data.
    size: usize,
    /// Known fields sorted by number for binary search during scanning.
    fields: Vec<Field>,
}

/// All P2P message schemas and the entry point for a top-level message.
struct Schemas {
    /// Message schemas indexed by the IDs stored in `Kind::Message`.
    messages: Vec<Schema>,
    /// Index of the top-level `KaspadMessage` schema.
    root: usize,
}

#[derive(Debug)]
enum ScanError {
    Malformed(&'static str),
    Exhausted,
    RecursionLimitReached,
}

impl ScanError {
    /// Translate scanner failures into the status returned to the P2P peer.
    fn into_status(self) -> Status {
        match self {
            Self::Malformed(message) => Status::internal(message),
            Self::Exhausted => Status::resource_exhausted("estimated P2P decoded allocation exceeds 110 MiB"),
            Self::RecursionLimitReached => Status::internal("P2P protobuf recursion limit reached"),
        }
    }
}

impl Schemas {
    /// `Self` means `Schemas`: return the completed table or a static error message.
    fn new() -> Result<Self, &'static str> {
        // Read the protobuf type and field definitions embedded in the binary at build time.
        let set = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).map_err(|_| "invalid P2P descriptor")?;
        let mut descriptors = Vec::new();
        for file in set.file {
            let package = file.package.unwrap_or_default();
            for message in file.message_type {
                let name = message.name.as_ref().ok_or("missing message name")?;
                descriptors.push((format!(".{package}.{name}"), message));
            }
        }
        // Give each message a numeric index so message fields can refer to their child schema.
        let indices: HashMap<_, _> = descriptors.iter().enumerate().map(|(i, (name, _))| (name.clone(), i)).collect();
        // Incoming P2P frames decode as KaspadMessage, so scanning starts at this schema.
        let root = *indices.get(".protowire.KaspadMessage").ok_or("missing P2P root")?;
        let mut messages = Vec::with_capacity(descriptors.len());
        // Pair each protobuf message definition with its generated Rust struct size and field metadata.
        for (name, descriptor) in descriptors {
            let size = generated_message_size(&name).ok_or("missing generated P2P message size")?;
            let mut fields = Vec::with_capacity(descriptor.field.len());
            for field in descriptor.field {
                let number = u32::try_from(field.number.ok_or("missing field number")?).map_err(|_| "invalid field number")?;
                if number == 0 {
                    return Err("invalid field number");
                }
                let kind = match field.r#type() {
                    Type::Message => Kind::Message(
                        *indices.get(field.type_name.as_ref().ok_or("missing message type")?).ok_or("unknown message type")?,
                    ),
                    Type::Bytes => Kind::Bytes,
                    Type::String => Kind::String,
                    Type::Double | Type::Fixed64 | Type::Sfixed64 => Kind::Fixed(8),
                    Type::Float | Type::Fixed32 | Type::Sfixed32 => Kind::Fixed(4),
                    Type::Int64 | Type::Uint64 | Type::Sint64 => Kind::Varint(8),
                    Type::Bool => Kind::Varint(1),
                    Type::Group => return Err("unsupported P2P group field"),
                    _ => Kind::Varint(4),
                };
                fields.push(Field { number, repeated: field.label() == Label::Repeated, kind });
            }
            // The scanner looks up field numbers with binary search.
            fields.sort_unstable_by_key(|field| field.number);
            messages.push(Schema { size, fields });
        }
        // Earlier `?` expressions return an error string; reaching here means the table is complete.
        Ok(Self { messages, root })
    }

    /// Inspect the protobuf bytes without decoding them into Rust message structs.
    fn scan(&self, bytes: &[u8]) -> Result<usize, ScanError> {
        // One total covers the outer KaspadMessage and all messages stored inside it.
        let mut estimate = 0;
        // Each frame remembers where to resume reading a message after scanning one of its children.
        let mut stack = Vec::new();
        self.enter_message(&mut stack, &mut estimate, self.root, bytes)?;

        // A protobuf message is a sequence of numbered fields. Read each field once.
        while let Some(mut frame) = stack.pop() {
            if frame.offset == frame.bytes.len() {
                continue;
            }
            // Every field starts with a key: its field number and a wire type describing its encoding.
            let (number, wire) = read_key(frame.bytes, &mut frame.offset)?;
            // A missing schema entry means this field is unknown to our version of the protocol.
            // Prost ignores unknown fields, so we consume their wire bytes without charging Rust storage.
            let field = self.messages[frame.schema]
                .fields
                .binary_search_by_key(&number, |candidate| candidate.number)
                .ok()
                .map(|i| self.messages[frame.schema].fields[i]);
            // After popping this frame, the stack contains its enclosing messages. Prost
            // checks the recursion budget when entering a message or skipping an unknown field.
            let remaining_depth = PROTOBUF_RECURSION_LIMIT.saturating_sub(stack.len());
            if remaining_depth == 0 && field.is_none_or(|field| matches!(field.kind, Kind::Message(_))) {
                return Err(ScanError::RecursionLimitReached);
            }
            // A field containing another message is visited after its length has been read.
            let mut child = None;
            // Repeated scalars have two encodings: unpacked repeats the field key for each value;
            // packed uses one key and length prefix followed by several values. Both fill the same Rust Vec.
            match wire {
                // Type 0 carries one varint value; a repeated field encoded here is unpacked.
                // Booleans and enums also use this wire type.
                0 => {
                    read_varint(frame.bytes, &mut frame.offset)?;
                    if let Some(Field { repeated, kind: Kind::Varint(size), .. }) = field {
                        // A singular scalar is already included in the message struct size charged
                        // by enter_message(). Repeated scalars need extra space in a Rust Vec.
                        if repeated {
                            charge(&mut estimate, size)?;
                        }
                    } else if field.is_some() {
                        // A known field encoded with the wrong wire type cannot be decoded as declared.
                        return Err(ScanError::Malformed("incorrect P2P protobuf wire type"));
                    }
                }
                // Types 1 and 5 carry one fixed-width value of eight or four bytes;
                // a repeated field encoded here is unpacked.
                1 | 5 => {
                    let width = if wire == 1 { 8 } else { 4 };
                    advance(frame.bytes, &mut frame.offset, width)?;
                    if let Some(Field { repeated, kind: Kind::Fixed(size), .. }) = field {
                        if size != width {
                            return Err(ScanError::Malformed("incorrect P2P protobuf wire type"));
                        }
                        // As above, a singular value is part of the struct; a repeated value
                        // adds one element to a Vec and needs its own allocation charge.
                        if repeated {
                            charge(&mut estimate, size)?;
                        }
                    } else if field.is_some() {
                        return Err(ScanError::Malformed("incorrect P2P protobuf wire type"));
                    }
                }
                // Type 2 starts with a byte length. Repeated scalars use it for packed values;
                // nested messages and strings/byte arrays also use it without being packed scalars.
                2 => {
                    // This is a borrowed slice of the input, not a copy of its bytes.
                    let value = read_variable_size_value(frame.bytes, &mut frame.offset)?;
                    if let Some(field) = field {
                        match field.kind {
                            Kind::Message(index) => {
                                // A nested message has Rust storage. Charge one struct per wire
                                // occurrence and schedule its fields for scanning.
                                child = Some((index, value));
                            }
                            Kind::Bytes | Kind::String => {
                                // A singular Vec/String header is included in the parent struct,
                                // but its owned bytes need a separate charge. A repeated field
                                // also needs one header for each element of its outer Vec.
                                if field.repeated {
                                    charge(&mut estimate, size_of::<Vec<u8>>())?;
                                }
                                charge(&mut estimate, value.len())?;
                            }
                            Kind::Varint(size) if field.repeated => {
                                // Packed encoding places many integers behind one length prefix.
                                // Count and charge each integer, not just this one field occurrence.
                                count_varints(value, size, &mut estimate)?;
                            }
                            Kind::Fixed(size) if field.repeated => {
                                // Each packed fixed-width value occupies exactly `size` bytes.
                                if value.len().checked_rem(size) != Some(0) {
                                    return Err(ScanError::Malformed("invalid packed P2P field length"));
                                }
                                charge(&mut estimate, value.len())?;
                            }
                            _ => return Err(ScanError::Malformed("incorrect P2P protobuf wire type")),
                        }
                    }
                }
                // Type 3 begins a legacy protobuf group. Only unknown groups are allowed here;
                // skip them as prost would, while accounting for the scanner's nesting stack.
                3 if field.is_none() => skip_unknown_group(frame.bytes, &mut frame.offset, number, &mut estimate, remaining_depth)?,
                _ => return Err(ScanError::Malformed("unsupported P2P protobuf wire type")),
            }
            // Keep enclosing frames on the stack until their children finish, even if
            // the child is the last field. The stack length then gives the message depth.
            if child.is_some() || frame.offset < frame.bytes.len() {
                stack.push(frame);
            }
            if let Some((index, value)) = child {
                self.enter_message(&mut stack, &mut estimate, index, value)?;
            }
        }
        // Every charge passed the budget check; prost can now decode this message.
        Ok(estimate)
    }

    /// Charge for a message instance and push its bytes onto the scanner's work stack.
    fn enter_message<'a>(
        &self,
        stack: &mut Vec<Frame<'a>>,
        estimate: &mut usize,
        index: usize,
        bytes: &'a [u8],
    ) -> Result<(), ScanError> {
        charge(estimate, self.messages[index].size)?;
        // Account for this scanner's own stack too, so deep input cannot exhaust memory here.
        charge(estimate, size_of::<Frame<'_>>())?;
        stack.push(Frame { schema: index, bytes, offset: 0 });
        Ok(())
    }
}

/// Position in one message while the scanner walks nested protobuf messages.
struct Frame<'a> {
    /// Index of this message's schema in `Schemas::messages`.
    schema: usize,
    /// Complete wire bytes of this message, borrowed from the decode buffer.
    bytes: &'a [u8],
    /// Next unread byte within `bytes`.
    offset: usize,
}

/// Add an estimated allocation cost, rejecting overflow or a total over the budget.
fn charge(estimate: &mut usize, bytes: usize) -> Result<(), ScanError> {
    *estimate = estimate.checked_add(bytes).ok_or(ScanError::Exhausted)?;
    if *estimate > P2P_MAX_ESTIMATED_DECODED_ALLOCATION_BYTES {
        return Err(ScanError::Exhausted);
    }
    Ok(())
}

/// Read one protobuf varint, advancing the offset and rejecting truncation or overflow.
fn read_varint(bytes: &[u8], offset: &mut usize) -> Result<u64, ScanError> {
    let mut value = 0;
    for shift in (0u32..=63).step_by(7) {
        let byte = *bytes.get(*offset).ok_or(ScanError::Malformed("truncated P2P varint"))?;
        *offset = (*offset).checked_add(1).ok_or(ScanError::Malformed("P2P varint offset overflow"))?;
        if shift == 63 && byte > 1 {
            return Err(ScanError::Malformed("P2P varint overflow"));
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    Err(ScanError::Malformed("P2P varint overflow"))
}

/// Split a protobuf field key into its field number and wire type.
fn read_key(bytes: &[u8], offset: &mut usize) -> Result<(u32, u8), ScanError> {
    let key = u32::try_from(read_varint(bytes, offset)?).map_err(|_| ScanError::Malformed("invalid P2P field key"))?;
    if key >> 3 == 0 {
        return Err(ScanError::Malformed("invalid P2P field number"));
    }
    Ok((key >> 3, (key & 7) as u8))
}

/// Return the next length-delimited field's bytes after checking its declared length.
fn read_variable_size_value<'a>(bytes: &'a [u8], offset: &mut usize) -> Result<&'a [u8], ScanError> {
    let length = usize::try_from(read_varint(bytes, offset)?).map_err(|_| ScanError::Malformed("P2P field length overflow"))?;
    let end = offset.checked_add(length).ok_or(ScanError::Malformed("P2P field length overflow"))?;
    let value = bytes.get(*offset..end).ok_or(ScanError::Malformed("truncated P2P field"))?;
    *offset = end;
    Ok(value)
}

/// Skip a fixed number of bytes without moving past the end of the message.
fn advance(bytes: &[u8], offset: &mut usize, length: usize) -> Result<(), ScanError> {
    let end = offset.checked_add(length).ok_or(ScanError::Malformed("P2P field length overflow"))?;
    if end > bytes.len() {
        return Err(ScanError::Malformed("truncated P2P field"));
    }
    *offset = end;
    Ok(())
}

/// Charge for every scalar value in a packed repeated varint field.
fn count_varints(bytes: &[u8], size: usize, estimate: &mut usize) -> Result<(), ScanError> {
    let mut offset = 0;
    while offset < bytes.len() {
        read_varint(bytes, &mut offset)?;
        charge(estimate, size)?;
    }
    Ok(())
}

/// Skip an unknown protobuf group and charge for the stack used to track nested groups.
fn skip_unknown_group(
    bytes: &[u8],
    offset: &mut usize,
    number: u32,
    estimate: &mut usize,
    remaining_depth: usize,
) -> Result<(), ScanError> {
    let mut groups = vec![number];
    charge(estimate, size_of::<u32>())?;
    while let Some(&current) = groups.last() {
        let (number, wire) = read_key(bytes, offset)?;
        // Prost consumes one recursion level for each field inside a group.
        // The group's closing tag is handled directly without descending.
        if wire != 4 && groups.len() >= remaining_depth {
            return Err(ScanError::RecursionLimitReached);
        }
        match wire {
            0 => {
                read_varint(bytes, offset)?;
            }
            1 => advance(bytes, offset, 8)?,
            2 => {
                read_variable_size_value(bytes, offset)?;
            }
            3 => {
                charge(estimate, size_of::<u32>())?;
                groups.push(number);
            }
            4 if number == current => {
                groups.pop();
            }
            5 => advance(bytes, offset, 4)?,
            _ => return Err(ScanError::Malformed("invalid unknown P2P protobuf group")),
        }
    }
    Ok(())
}

/// Tonic codec that keeps prost encoding and checks the allocation estimate before decoding.
#[derive(Default)]
pub(crate) struct P2pCodec {}

impl Codec for P2pCodec {
    type Encode = KaspadMessage;
    type Decode = KaspadMessage;
    type Encoder = ProstEncoder<KaspadMessage>;
    type Decoder = P2pDecoder;

    /// Use prost's normal encoder for outgoing messages.
    fn encoder(&mut self) -> Self::Encoder {
        ProstEncoder::default()
    }
    /// Use the budget-checking decoder for incoming messages.
    fn decoder(&mut self) -> Self::Decoder {
        P2pDecoder
    }
}

/// Stateless decoder for one incoming `KaspadMessage` at a time.
pub(crate) struct P2pDecoder;

impl Decoder for P2pDecoder {
    type Item = KaspadMessage;
    type Error = Status;

    /// Scan the complete decompressed message before allowing prost to allocate Rust values.
    fn decode(&mut self, buf: &mut DecodeBuf<'_>) -> Result<Option<Self::Item>, Self::Error> {
        if buf.chunk().len() != buf.remaining() {
            return Err(Status::internal("noncontiguous P2P decode buffer"));
        }
        SCHEMAS.scan(buf.chunk()).map_err(ScanError::into_status)?;
        KaspadMessage::decode(buf).map(Some).map_err(|error| Status::internal(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut value: usize) -> Vec<u8> {
        let mut result = Vec::new();
        while value >= 128 {
            result.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        result.push(value as u8);
        result
    }

    fn length_delimited(number: usize, value: &[u8]) -> Vec<u8> {
        let mut result = varint((number << 3) | 2);
        result.extend(varint(value.len()));
        result.extend_from_slice(value);
        result
    }

    #[test]
    fn empty_headers_hit_allocation_budget_before_prost() {
        // Each empty BlockHeader uses only two wire bytes but a full Rust struct.
        let header_cost = size_of::<crate::pb::BlockHeader>() + size_of::<Frame<'_>>();
        let payload = [0x0a, 0x00].repeat(P2P_MAX_ESTIMATED_DECODED_ALLOCATION_BYTES / header_cost + 1);
        let message = length_delimited(41, &payload);
        assert!(matches!(SCHEMAS.scan(&message), Err(ScanError::Exhausted)));

        // The limit is in estimated bytes: more than 131,072 small elements
        // remain valid when their total estimate fits the budget.
        let payload = [0x0a, 0x00].repeat(140_000);
        let message = length_delimited(41, &payload);
        assert!(SCHEMAS.scan(&message).is_ok());
    }

    #[test]
    fn nested_parent_instances_share_the_budget() {
        // Each header is under the budget, but their nested parent arrays exceed it together.
        let parent_cost = size_of::<crate::pb::BlockLevelParents>() + size_of::<Frame<'_>>();
        let parents = [0x62, 0x00].repeat(P2P_MAX_ESTIMATED_DECODED_ALLOCATION_BYTES / parent_cost / 2 + 1);
        let header = length_delimited(1, &parents);
        let mut headers = header.clone();
        headers.extend(header);
        assert!(matches!(SCHEMAS.scan(&length_delimited(41, &headers)), Err(ScanError::Exhausted)));
    }

    #[test]
    fn equally_sized_bytes_payload_remains_within_budget() {
        let transaction = length_delimited(8, &vec![0; 500_000]);
        let message = length_delimited(3, &transaction);
        assert!(SCHEMAS.scan(&message).is_ok());
        assert!(KaspadMessage::decode(message.as_slice()).is_ok());

        // The flow layer sends chunks of up to 20 MiB.
        let transaction = length_delimited(8, &vec![0; 20 * 1024 * 1024]);
        assert!(SCHEMAS.scan(&length_delimited(3, &transaction)).is_ok());
    }

    #[test]
    fn malformed_and_unknown_fields_are_handled() {
        let malformed = length_delimited(41, &[0x0a, 0x01]);
        assert!(matches!(SCHEMAS.scan(&malformed), Err(ScanError::Malformed(_))));
        // Unknown fields are skipped, just as prost skips them.
        assert!(SCHEMAS.scan(&length_delimited(999, &[0; 64])).is_ok());
        let nested_unknown_group = [0xa3, 0x06, 0xab, 0x06, 0xac, 0x06, 0xa4, 0x06];
        assert!(SCHEMAS.scan(&nested_unknown_group).is_ok());
        assert!(KaspadMessage::decode(nested_unknown_group.as_slice()).is_ok());
    }

    #[test]
    #[allow(clippy::arithmetic_side_effects, reason = "tests small depths around the recursion limit")]
    fn unknown_groups_share_prosts_recursion_limit_with_enclosing_messages() {
        // Test unknown groups at the root and inside a BlockHeader in a BlockHeaders message.
        for fields in [&[][..], &[41, 1][..]] {
            let group_limit = PROTOBUF_RECURSION_LIMIT - fields.len();
            for (depth, contents, accepted) in [
                (group_limit - 1, &[0xa0, 0x06, 1][..], true),
                (group_limit, &[][..], true),
                (group_limit, &[0xa0, 0x06, 1], false),
                (group_limit + 1, &[], false),
            ] {
                let mut groups = [0xa3, 0x06].repeat(depth);
                groups.extend_from_slice(contents);
                groups.extend([0xa4, 0x06].repeat(depth));
                let message = fields.iter().rev().fold(groups, |child, &field| length_delimited(field, &child));

                assert_eq!(KaspadMessage::decode(message.as_slice()).is_ok(), accepted);
                let scan_result = SCHEMAS.scan(&message);
                if accepted {
                    assert!(scan_result.is_ok(), "{scan_result:?}");
                } else {
                    assert!(matches!(scan_result, Err(ScanError::RecursionLimitReached)), "{scan_result:?}");
                }
            }
        }
    }

    #[test]
    fn packed_and_unpacked_scalar_values_share_the_byte_budget() {
        let empty = SCHEMAS.scan(&length_delimited(51, &[])).unwrap();
        // daaWindowIndices is a repeated uint64 field. Proto3 accepts both forms.
        let mut value = length_delimited(2, &[1, 2, 3, 4, 5]);
        value.extend([0x10, 1, 0x10, 2, 0x10, 3, 0x10, 4, 0x10, 5]);
        let estimate = SCHEMAS.scan(&length_delimited(51, &value)).unwrap();
        assert_eq!(estimate - empty, 10 * size_of::<u64>());
    }
}
