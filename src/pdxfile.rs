//! Helper functions for loading pdx script files in various character encodings.
//!
//! The main entry point is [`PdxFile`].

use crate::block::Block;
use crate::filecache::FileCache;
use crate::fileset::FileEntry;
use crate::parse::ParserMemory;
use crate::parse::pdxfile::parse_pdx_file;
use crate::report::{ErrorKey, err, warn};
use crate::unsaved::read_to_string;

const BOM_UTF8_BYTES: &[u8] = b"\xef\xbb\xbf";
const BOM_UTF8_LEN: usize = BOM_UTF8_BYTES.len();
const BOM_CHAR: char = '\u{feff}';

static WITH_BOM: FileCache<Block> = FileCache::new();
static OPTIONAL_BOM: FileCache<Block> = FileCache::new();

/// Forget the parsed files that were not used since the last call.
pub fn remove_unused_files() {
    WITH_BOM.remove_unused();
    OPTIONAL_BOM.remove_unused();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PdxEncoding {
    Utf8Bom,
    Utf8OptionalBom,
}

pub struct PdxFile {}

impl PdxFile {
    /// Internal function to read a file in UTF-8 encoding.
    fn read_utf8(entry: &FileEntry) -> Option<String> {
        match read_to_string(entry.fullpath()) {
            Ok(contents) => Some(contents),
            Err(e) => {
                let msg = "could not read file";
                let info = &format!("{e:#}");
                err(ErrorKey::ReadError).msg(msg).info(info).loc(entry).push();
                None
            }
        }
    }

    /// Parse a UTF-8 file that should start with a BOM (Byte Order Marker).
    pub fn read(entry: &FileEntry, parser: &ParserMemory) -> Option<Block> {
        WITH_BOM.get_or_parse(entry, || Self::parse(entry, parser))
    }

    fn parse(entry: &FileEntry, parser: &ParserMemory) -> Option<Block> {
        let contents = Self::read_utf8(entry)?;
        if contents.starts_with(BOM_CHAR) {
            Some(parse_pdx_file(entry, contents, BOM_UTF8_LEN, parser))
        } else {
            let msg = "Expected UTF-8 BOM encoding";
            warn(ErrorKey::Encoding).msg(msg).abbreviated(entry).push();
            Some(parse_pdx_file(entry, contents, 0, parser))
        }
    }

    /// Parse a UTF-8 file that may optionally start with a BOM (Byte Order Marker).
    pub fn read_optional_bom(entry: &FileEntry, parser: &ParserMemory) -> Option<Block> {
        OPTIONAL_BOM.get_or_parse(entry, || Self::parse_optional_bom(entry, parser))
    }

    fn parse_optional_bom(entry: &FileEntry, parser: &ParserMemory) -> Option<Block> {
        let contents = Self::read_utf8(entry)?;
        if contents.starts_with(BOM_CHAR) {
            Some(parse_pdx_file(entry, contents, BOM_UTF8_LEN, parser))
        } else {
            Some(parse_pdx_file(entry, contents, 0, parser))
        }
    }

    pub fn read_encoded(
        entry: &FileEntry,
        encoding: PdxEncoding,
        parser: &ParserMemory,
    ) -> Option<Block> {
        match encoding {
            PdxEncoding::Utf8Bom => Self::read(entry, parser),
            PdxEncoding::Utf8OptionalBom => Self::read_optional_bom(entry, parser),
        }
    }
}
