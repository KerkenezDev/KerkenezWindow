# Third-Party Open Source Notices

KerkenezWindow is built with the following open-source Rust crates (as recorded in `Cargo.lock`). Each component remains licensed under its respective license and copyright terms.

## Direct Dependencies

| Crate | Version | License | Authors / Copyright | Repository |
| --- | --- | --- | --- | --- |
| `windows` | 0.62.2 | MIT OR Apache-2.0 | Copyright (c) Microsoft Corporation | https://github.com/microsoft/windows-rs |
| `serde` | 1.0.229 | MIT OR Apache-2.0 | Erick Tryzelaar, David Tolnay | https://github.com/serde-rs/serde |
| `serde_json` | 1.0.154 | MIT OR Apache-2.0 | Erick Tryzelaar, David Tolnay | https://github.com/serde-rs/json |

## Transitive Dependencies

### `windows-rs` Supporting Crates
Copyright (c) Microsoft Corporation — Licensed under `MIT OR Apache-2.0` — https://github.com/microsoft/windows-rs

- `windows-collections` `0.3.2`
- `windows-core` `0.62.2`
- `windows-future` `0.3.2`
- `windows-implement` `0.60.2`
- `windows-interface` `0.59.3`
- `windows-link` `0.2.1`
- `windows-numerics` `0.3.1`
- `windows-result` `0.4.1`
- `windows-strings` `0.5.1`
- `windows-threading` `0.2.1`

### `serde` Supporting Crates
Authors: Erick Tryzelaar, David Tolnay — Licensed under `MIT OR Apache-2.0` — https://github.com/serde-rs/serde

- `serde_core` `1.0.229`
- `serde_derive` `1.0.229`

### Other Transitive Crates

| Crate | Version | License | Authors / Copyright | Repository |
| --- | --- | --- | --- | --- |
| `itoa` | 1.0.19 | MIT OR Apache-2.0 | David Tolnay | https://github.com/dtolnay/itoa |
| `memchr` | 2.8.3 | Unlicense OR MIT | Copyright (c) 2015 Andrew Gallant, bluss | https://github.com/BurntSushi/memchr |
| `proc-macro2` | 1.0.107 | MIT OR Apache-2.0 | David Tolnay, Alex Crichton | https://github.com/dtolnay/proc-macro2 |
| `quote` | 1.0.47 | MIT OR Apache-2.0 | David Tolnay | https://github.com/dtolnay/quote |
| `syn` | 2.0.119, 3.0.10 | MIT OR Apache-2.0 | David Tolnay | https://github.com/dtolnay/syn |
| `unicode-ident` | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | David Tolnay; Unicode data Copyright © 1991-2023 Unicode, Inc. | https://github.com/dtolnay/unicode-ident |
| `zmij` | 1.0.23 | MIT | David Tolnay | https://github.com/dtolnay/zmij |

---

## License Notice References

- **MIT License**: https://opensource.org/license/mit
- **Apache License, Version 2.0**: https://www.apache.org/licenses/LICENSE-2.0
- **The Unlicense**: https://unlicense.org/
- **Unicode License V3 (`Unicode-3.0`)**: https://www.unicode.org/license.txt

Unless explicitly stated otherwise, dependencies dual-licensed as `MIT OR Apache-2.0` or `Unlicense OR MIT` are used in accordance with the MIT option compatible with this project's MIT license; `unicode-ident` additionally includes the Unicode-3.0 terms for its bundled Unicode character property tables (`Unicode Data Files and Software`).
