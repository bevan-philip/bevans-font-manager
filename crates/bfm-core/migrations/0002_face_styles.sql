-- Each face's OS/2 weight class, width class and italic bit, so a family's
-- faces can be listed in order. The defaults (regular, normal width, upright)
-- are what a face without an OS/2 table gets. The migration's Rust step then
-- reads the values of existing faces from their stored files.
ALTER TABLE fonts ADD COLUMN weight INTEGER NOT NULL DEFAULT 400
    CHECK (weight BETWEEN 1 AND 1000);
ALTER TABLE fonts ADD COLUMN width INTEGER NOT NULL DEFAULT 5
    CHECK (width BETWEEN 1 AND 9);
ALTER TABLE fonts ADD COLUMN italic INTEGER NOT NULL DEFAULT 0
    CHECK (italic IN (0, 1));
