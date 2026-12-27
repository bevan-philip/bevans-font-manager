//! Reading only the parts of a font file that are needed.
//!
//! [`SparseFile`] holds a buffer as long as the file, in which only the parts
//! asked for are filled in. The parsers in [`crate::sfnt`] and
//! [`crate::fontparse`] run on that buffer unchanged, so there is one way to
//! parse a font however it was read. Large buffers cost little more than what
//! is loaded: the allocator hands out zeroed pages the OS only backs once
//! they are written.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

use crate::sfnt;

/// Read at once on opening. Covers the header, and in most files that are not
/// collections the table directory too.
const FIRST_READ: usize = 4096;

/// The parser only checks that `cmap` is there and long enough for the
/// encoding records it declares; the count is in the first 4 bytes.
const CMAP_PREFIX: usize = 4;

/// A font file and the parts of it read so far.
///
/// Loading skips what is malformed instead of reporting it: the parser that
/// then runs on [`SparseFile::bytes`] meets the same malformed bytes.
pub struct SparseFile<R> {
    source: R,
    bytes: Vec<u8>,
    loaded: Vec<Range<usize>>,
}

impl<R: Read + Seek> SparseFile<R> {
    pub fn open(mut source: R) -> io::Result<Self> {
        let len = usize::try_from(source.seek(SeekFrom::End(0))?).map_err(io::Error::other)?;
        let mut file = Self {
            source,
            bytes: vec![0; len],
            loaded: Vec::new(),
        };
        file.load(0, FIRST_READ)?;
        file.load(0, sfnt::header_len(&file.bytes))?;
        Ok(file)
    }

    /// Reads everything [`sfnt::extract_face`] copies for the face at `index`.
    /// Tables that faces share are read once.
    pub fn load_face(&mut self, index: u32) -> io::Result<()> {
        if !sfnt::is_collection(&self.bytes) {
            return self.load(0, self.bytes.len());
        }
        let Ok(base) = sfnt::face_offset(&self.bytes, index) else {
            return Ok(());
        };
        self.load_directory(base)?;
        let Ok(directory) = sfnt::table_directory(&self.bytes, base) else {
            return Ok(());
        };
        for record in directory.records {
            self.load(record.offset as usize, record.length as usize)?;
        }
        Ok(())
    }

    /// Reads what [`crate::fontparse::parse`] looks at in every face.
    pub fn load_names(&mut self) -> io::Result<()> {
        let Ok(offsets) = sfnt::face_offsets(&self.bytes) else {
            return Ok(());
        };
        for base in offsets {
            self.load_directory(base)?;
            let Ok(directory) = sfnt::table_directory(&self.bytes, base) else {
                continue;
            };
            for record in directory.records {
                let length = record.length as usize;
                match &record.tag {
                    b"head" | b"maxp" | b"name" | b"OS/2" => {
                        self.load(record.offset as usize, length)?
                    }
                    b"cmap" => self.load(record.offset as usize, length.min(CMAP_PREFIX))?,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// The file's length in bytes, with every part not yet loaded zero.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn load_directory(&mut self, base: u32) -> io::Result<()> {
        self.load(base as usize, sfnt::DIRECTORY_HEADER_LEN)?;
        self.load(base as usize, sfnt::directory_len(&self.bytes, base))
    }

    /// Reads `len` bytes at `start`, or up to the end of the file, unless
    /// they are already there.
    fn load(&mut self, start: usize, len: usize) -> io::Result<()> {
        let end = start.saturating_add(len).min(self.bytes.len());
        let present = |r: &Range<usize>| r.start <= start && end <= r.end;
        if start >= end || self.loaded.iter().any(present) {
            return Ok(());
        }
        self.source.seek(SeekFrom::Start(start as u64))?;
        self.source.read_exact(&mut self.bytes[start..end])?;
        self.loaded.push(start..end);
        Ok(())
    }
}
