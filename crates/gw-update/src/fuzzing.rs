//! Entry points that skip the signature check, for the fuzz targets and property tests only.

use crate::manifest::{Manifest, SchemaError};

/// Parses and schema-checks manifest bytes without verifying a signature.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, SchemaError> {
    Manifest::parse(bytes)
}
