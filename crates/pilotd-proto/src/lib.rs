pub const PROTOCOL_VERSION: u32 = 1;
pub const MIN_SUPPORTED_PROTOCOL_VERSION: u32 = 1;
pub const MAX_SUPPORTED_PROTOCOL_VERSION: u32 = 1;

pub const SESSION_ID_LEN: usize = 16;
pub const MAX_LOSS_PPM: u32 = 1_000_000;

pub const META_NODE_ID: &str = "x-node-id";
pub const META_CONN_ID: &str = "x-conn-id";
pub const META_AUTHORIZATION: &str = "authorization";

pub const FILE_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pilotd_descriptor.bin"));

#[allow(clippy::result_large_err)]
pub mod v1 {
    tonic::include_proto!("pilotd.v1");
}

pub mod validate;
