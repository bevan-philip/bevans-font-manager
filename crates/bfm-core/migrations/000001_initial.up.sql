CREATE TABLE fonts (
    id INTEGER PRIMARY KEY,

    family_name TEXT NOT NULL,
    subfamily_name TEXT NOT NULL DEFAULT 'Regular',
    full_name TEXT,
    postscript_name TEXT,

    normalized_family_name TEXT NOT NULL,
    normalized_subfamily_name TEXT NOT NULL,
    normalized_full_name TEXT,
    normalized_postscript_name TEXT,

    version TEXT,
    manufacturer TEXT,
    designer TEXT,
    license TEXT,
    description TEXT,

    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),

    UNIQUE (normalized_family_name, normalized_subfamily_name)
);

CREATE INDEX idx_fonts_family ON fonts (normalized_family_name);
CREATE INDEX idx_fonts_postscript ON fonts (normalized_postscript_name);
CREATE INDEX idx_fonts_full_name ON fonts (normalized_full_name);

CREATE TABLE font_files (
    id INTEGER PRIMARY KEY,

    sha256 TEXT NOT NULL UNIQUE,
    original_filename TEXT NOT NULL,
    format TEXT NOT NULL CHECK (format IN ('ttf', 'otf', 'ttc', 'otc')),
    byte_size INTEGER NOT NULL CHECK (byte_size >= 0),
    face_count INTEGER NOT NULL CHECK (face_count > 0),

    data BLOB NOT NULL,

    imported_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE INDEX idx_font_files_imported_at ON font_files (imported_at);
CREATE INDEX idx_font_files_format ON font_files (format);

CREATE TABLE font_file_faces (
    font_file_id INTEGER NOT NULL REFERENCES font_files(id) ON DELETE CASCADE,
    font_id INTEGER NOT NULL REFERENCES fonts(id) ON DELETE CASCADE,
    collection_index INTEGER NOT NULL CHECK (collection_index >= 0),

    PRIMARY KEY (font_file_id, font_id),
    UNIQUE (font_file_id, collection_index),
    UNIQUE (font_id)
);

CREATE INDEX idx_font_file_faces_font_id ON font_file_faces (font_id);

CREATE TRIGGER delete_font_after_file_face_delete
AFTER DELETE ON font_file_faces
FOR EACH ROW
BEGIN
    DELETE FROM fonts
    WHERE id = OLD.font_id;
END;

CREATE TABLE font_names (
    id INTEGER PRIMARY KEY,
    font_id INTEGER NOT NULL REFERENCES fonts(id) ON DELETE CASCADE,

    name_id INTEGER NOT NULL,
    platform_id INTEGER NOT NULL,
    encoding_id INTEGER NOT NULL,
    language_id INTEGER NOT NULL,
    value TEXT NOT NULL,

    UNIQUE (
        font_id,
        name_id,
        platform_id,
        encoding_id,
        language_id,
        value
    )
);

CREATE INDEX idx_font_names_font_id ON font_names (font_id);
CREATE INDEX idx_font_names_name_id ON font_names (name_id);
