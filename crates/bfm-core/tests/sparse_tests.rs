use std::io::{self, Cursor, Read, Seek, SeekFrom};

use bfm_core::fontparse;
use bfm_core::library::{self, FaceReader};
use bfm_core::sfnt;
use bfm_core::sparse::SparseFile;

use crate::common::{TestLibrary, fixture, fixture_path};

/// Counts the bytes read through it.
struct Counting<R> {
    inner: R,
    read: usize,
}

impl<R: Read> Read for &mut Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n;
        Ok(n)
    }
}

impl<R: Seek> Seek for &mut Counting<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// Fixtures, each cut short at several lengths and with single bytes of its
/// header and first table directory changed.
fn whole_and_damaged() -> Vec<Vec<u8>> {
    [
        "go-regular.ttf",
        "go-regular-bold.ttc",
        "missing-family.ttf",
    ]
    .into_iter()
    .map(fixture)
    .flat_map(|data| {
        let cut = [
            0,
            3,
            11,
            12,
            13,
            40,
            300,
            5000,
            data.len() / 2,
            data.len() - 1,
        ]
        .map(|len| data[..len].to_vec());
        let changed = (0..320).flat_map(|at| {
            [0x00, 0x7f, 0xff].map(|value| {
                let mut data = data.clone();
                data[at] = value;
                data
            })
        });
        cut.into_iter()
            .chain(changed)
            .chain([data.clone()])
            .collect::<Vec<_>>()
    })
    .collect()
}

#[test]
fn a_face_extracts_the_same_from_a_sparse_file() {
    for data in whole_and_damaged() {
        for index in 0..3 {
            let mut file = SparseFile::open(Cursor::new(&data)).unwrap();
            file.load_face(index).unwrap();
            assert!(
                sfnt::extract_face(file.bytes(), index) == sfnt::extract_face(&data, index),
                "face {index} differs"
            );
        }
    }
}

#[test]
fn names_parse_the_same_from_a_sparse_file() {
    for data in whole_and_damaged() {
        let mut file = SparseFile::open(Cursor::new(&data)).unwrap();
        file.load_names().unwrap();
        assert_eq!(fontparse::parse(file.bytes()), fontparse::parse(&data));
    }
}

#[test]
fn names_are_a_small_part_of_a_file() {
    let data = fixture("go-regular-bold.ttc");
    let mut source = Counting {
        inner: Cursor::new(&data),
        read: 0,
    };
    let mut file = SparseFile::open(&mut source).unwrap();
    file.load_names().unwrap();
    drop(file);
    assert!(source.read < data.len() / 10, "{}", source.read);
}

#[test]
fn one_face_of_a_collection_reads_only_its_own_tables() {
    let data = fixture("go-regular-bold.ttc");
    let face = sfnt::extract_face(&data, 1).unwrap().len();
    let mut source = Counting {
        inner: Cursor::new(&data),
        read: 0,
    };
    let mut file = SparseFile::open(&mut source).unwrap();
    file.load_face(1).unwrap();
    file.load_face(1).unwrap();
    drop(file);
    assert!(source.read < face + 8192, "{} for {face}", source.read);
    assert!(source.read < data.len());
}

#[test]
fn a_reader_moves_between_files_and_survives_errors() {
    let mut lib = TestLibrary::new();
    let mut import = |name| {
        library::import_file(lib.db.conn_mut(), &fixture_path(name))
            .unwrap()
            .font_file_id
    };
    let collection = import("go-regular-bold.ttc");
    let single = import("typographic-family-precedence.ttf");
    let ttc = fixture("go-regular-bold.ttc");

    let mut reader = FaceReader::new(lib.db.conn());
    let regular = reader.face(collection, 0).unwrap();
    assert!(reader.face(collection, 9).is_err());
    let bold = reader.face(collection, 1).unwrap();
    assert!(regular == *sfnt::extract_face(&ttc, 0).unwrap());
    assert!(bold == *sfnt::extract_face(&ttc, 1).unwrap());
    let other = reader.face(single, 0).unwrap();
    assert!(other == fixture("typographic-family-precedence.ttf"));
    assert!(reader.face(collection, 0).unwrap() == regular);
    assert!(fontparse::parse(&bold).is_ok());
}
