# Font fixtures

Source fonts come from `golang.org/x/image/font/gofont`, specifically the Go
Regular and Go Bold fonts. They are distributed with the Go project under the
Go license, a BSD-style license. See:

- https://pkg.go.dev/golang.org/x/image/font/gofont/goregular
- https://pkg.go.dev/golang.org/x/image/font/gofont/gobold
- https://cs.opensource.google/go/x/image/+/master:LICENSE

The other fixtures are generated from these two. How each one was altered is
described on the test that uses it, in `crates/bfm-core/tests/parse_tests.rs`
and `import_tests.rs`.
