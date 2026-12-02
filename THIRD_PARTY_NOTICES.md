# Third-Party Notices & Attributions

This document lists third-party libraries, vendored components, and protocol/data references used by `eldenring-steamcontroller` (`er_steamcontroller.dll`). Include this file alongside `LICENSE` and `LICENSE-EXCEPTION` when redistributing compiled binaries.

No FromSoftware or Bandai Namco game assets, textures, spell icons, fonts, binaries, or encryption keys are bundled in this repository. Spell icons and system serif fonts are read locally from the user's own installation at runtime.

---

## 1. `fromsoftware-rs` (`eldenring`, `fromsoftware-shared`, `fromsoftware-shared-macros`, `fromsoftware-shared-stl`)

- **Repository:** https://github.com/vswarte/fromsoftware-rs (also `vswarte/eldenring-rs`)
- **License:** Dual-licensed under `MIT NON-AI License` or `Apache NON-AI License, Version 2.0`
- **Upstream credits noted by `fromsoftware-rs`:** Tremwil, Dasaav (`libER`, `from-singleton`), Sfix, Yui, Vawser, and contributors to TGA / Paramdex.

```text
MIT NON-AI License

Copyright (c) 2025 Vincent Swarte

Permission is hereby granted, free of charge, to any person obtaining a copy of the software and associated documentation files (the "Software"),
to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions.

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

In addition, the following restrictions apply:

1. The Software and any modifications made to it may not be used for the purpose of training or improving machine learning algorithms,
including but not limited to artificial intelligence, natural language processing, or data mining. This condition applies to any derivatives,
modifications, or updates based on the Software code. Any usage of the Software in an AI-training dataset is considered a breach of this License.

2. The Software may not be included in any dataset used for training or improving machine learning algorithms,
including but not limited to artificial intelligence, natural language processing, or data mining.

3. Any person or organization found to be in violation of these restrictions will be subject to legal action and may be held liable
for any damages resulting from such use.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

---

## 2. `hudhook`

- **Repository:** https://github.com/veeenu/hudhook
- **License:** MIT License

```text
MIT License

Copyright (c) 2020-2024 Andrea Venuta

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

---

## 3. Dear ImGui (via `imgui` / `imgui-sys`)

- **Repositories:** https://github.com/ocornut/imgui, https://github.com/imgui-rs/imgui-rs
- **License:** MIT License (`imgui-rs` is dual-licensed `MIT OR Apache-2.0`)

```text
The MIT License (MIT)

Copyright (c) 2014-2023 Omar Cornut

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

---

## 4. MinHook & Hacker Disassembler Engine (vendored in `hudhook`)

- **Repository:** https://github.com/TsudaKageyu/minhook
- **License:** BSD-2-Clause License

```text
MinHook - The Minimalistic API Hooking Library for x64/x86
Copyright (C) 2009-2017 Tsuda Kageyu.
All rights reserved.

Portions of this software (Hacker Disassembler Engine 32/64 C) are
Copyright (c) 2008-2009, Vyacheslav Patkov.
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

 1. Redistributions of source code must retain the above copyright
    notice, this list of conditions and the following disclaimer.
 2. Redistributions in binary form must reproduce the above copyright
    notice, this list of conditions and the following disclaimer in the
    documentation and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

---

## 5. Direct Rust Crate Dependencies

All remaining direct and transitive Rust crates in `Cargo.lock` are licensed under standard permissive licenses (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `Zlib`, `0BSD`, `Unlicense`, `Unicode-3.0`, and `Apache-2.0 WITH LLVM-exception`):

| Crate | License | Repository |
| --- | --- | --- |
| `aes` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/block-ciphers |
| `base64` | `MIT OR Apache-2.0` | https://github.com/marshallpierce/rust-base64 |
| `dds` | `MIT OR Apache-2.0` | https://github.com/image-rs/image-dds |
| `flate2` | `MIT OR Apache-2.0` | https://github.com/rust-lang/flate2-rs |
| `num-bigint` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-bigint |
| `png` | `MIT OR Apache-2.0` | https://github.com/image-rs/image-png |
| `serde` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde |
| `toml` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml |
| `tracing`, `tracing-appender`, `tracing-subscriber` | `MIT` | https://github.com/tokio-rs/tracing |
| `tracing-panic` | `MIT OR Apache-2.0` | https://github.com/LukeMathWalker/officina |
| `windows` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs |

Notable transitive permissive notices:
- `encoding_rs` (`(Apache-2.0 OR MIT) AND BSD-3-Clause`) — https://github.com/hsivonen/encoding_rs
- `zlib-rs` (`Zlib`) — https://github.com/trifectatechfoundation/zlib-rs
- `undname` (`Apache-2.0 WITH LLVM-exception`) — https://github.com/Ryan-rsm-McKenzie/undname-rs

---

## 6. Protocol, Data & Format References

No source code was copied from the following projects; their public specifications and ID tables were referenced for compatibility:

- **SoulsMods/Paramdex** (`MIT License`, https://github.com/soulsmods/Paramdex) — Base Game and Shadow of the Erdtree spell ID → English display name table (`ER/Names/Magic.txt`) referenced in `crates/mod-dll/src/spells.rs`.
- **Simple DirectMedia Layer (SDL3)** (`zlib License`, https://github.com/libsdl-org/SDL) — Steam Controller 2 ("Triton") HID input report field offsets and button masks (`SDL_hidapi_steam_triton.c`, `steam/controller_structs.h`) referenced in `crates/core/src/triton.rs`.
- **SoulsFormats & the Souls modding community** (https://github.com/JKAnderson/SoulsFormats) — Documentation of FromSoftware's BHD5, BHF4, DCX, and TPF container formats referenced in `crates/mod-dll/src/bhd.rs`.
