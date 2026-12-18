#!/bin/sh
# Rewrites the Rust crate part at the end of THIRD-PARTY-NOTICES.txt from Cargo.lock;
# the font part above it is kept as written. Run it after changing dependencies:
# CI fails while the file is out of date.
# Needs cargo-about: cargo install cargo-about --locked --features cli
set -eu
cd "$(dirname "$0")/.."
heading='Rust crates compiled into Hematite'
fonts=$(sed "/^$heading\$/,\$d" THIRD-PARTY-NOTICES.txt)
crates=$(cargo about generate --locked about.hbs)
# some crates ship their license with CRLF line ends
printf '%s\n\n\n%s\n' "$fonts" "$crates" | tr -d '\r' > THIRD-PARTY-NOTICES.txt
