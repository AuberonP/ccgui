// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
fn main() {
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::path::Path::new("assets/app.ico").exists()
    {
        let _ = winresource::WindowsResource::new()
            .set_icon("assets/app.ico")
            .compile();
    }
    println!("cargo:rerun-if-changed=assets/app.ico");
}
