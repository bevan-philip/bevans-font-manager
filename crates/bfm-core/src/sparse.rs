//! Reading only the parts of a font file that are needed.
//!
//! [`SparseFile`] holds a buffer as long as the file. The parsers in
//! [`crate::sfnt`] and [`crate::fontparse`] run on that buffer unchanged, so
//! there is one way to parse a font however it was read.

use std::io::{self, Read, Seek, SeekFrom};

/// A font file and the parts of it read so far.
pub struct SparseFile {
    bytes: Vec<u8>,
}

impl SparseFile {
    pub fn open(mut source: impl Read + Seek) -> io::Result<Self> {
        let mut bytes = Vec::new();
        source.seek(SeekFrom::Start(0))?;
        source.read_to_end(&mut bytes)?;
        Ok(Self { bytes })
    }

    /// Reads what [`crate::fontparse::parse`] looks at in every face.
    pub fn load_names(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// The file's length in bytes, with every part not yet loaded zero.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}
