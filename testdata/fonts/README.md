# Font fixtures

Source fonts come from `golang.org/x/image/font/gofont`, specifically the Go
Regular and Go Bold fonts. They are distributed with the Go project under the
Go license, a BSD-style license. See:

- https://pkg.go.dev/golang.org/x/image/font/gofont/goregular
- https://pkg.go.dev/golang.org/x/image/font/gofont/gobold
- https://cs.opensource.google/go/x/image/+/master:LICENSE

Generated fixtures:

- `go-regular.ttf`: Go Regular TTF.
- `go-regular.otf`: Go Regular sfnt data with an `.otf` extension for import
  path coverage. The outlines remain TrueType-flavored OpenType data.
- `go-regular-bold.ttc`: TTC containing Go Regular and Go Bold.
- `missing-subfamily.ttf`: Go Regular with name ID 2 records zeroed.
- `missing-family.ttf`: Go Regular with name ID 1 records zeroed.
- `conflicting-collection.ttc`: TTC containing two Go Regular faces, used to
  exercise duplicate logical faces within one collection.
- `sentinel-family-with-typographic.ttf`: Go Regular with name IDs 1/4/6
  rewritten to the placeholder value `"false"` and a valid name ID 16
  (`"Anton"`) added, matching webfont-kit tooling that corrupts the legacy
  name fields but leaves the typographic family alone.
- `sentinel-family-without-typographic.ttf`: same as above but with no name ID
  16 present, so there is no fallback to recover a real family name from.
- `typographic-family-precedence.ttf`: Go Regular with a legacy name ID 1/2
  (`"Foo Black"`/`"Regular"`) that intentionally differs from name ID 16/17
  (`"Foo"`/`"Black"`), used to confirm 16/17 are preferred unconditionally
  rather than only as an error fallback.
