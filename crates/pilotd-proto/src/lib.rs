pub const PROTOCOL_VERSION: u32 = 1;

pub const FILE_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pilotd_descriptor.bin"));

pub mod v1 {
    tonic::include_proto!("pilotd.v1");
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn protocol_metadata_round_trip() {
        let msg = v1::ProtocolMetadata {
            protocol_version: PROTOCOL_VERSION,
        };
        let encoded = msg.encode_to_vec();
        let decoded = v1::ProtocolMetadata::decode(encoded.as_slice()).unwrap();
        assert_eq!(decoded.protocol_version, PROTOCOL_VERSION);
        assert!(!FILE_DESCRIPTOR_SET.is_empty());
    }
}
