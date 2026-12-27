# Third-Party Notices

This document lists third-party assets and statically linked Rust crates distributed with ZGSTokenBar.

## Embedded UI assets

- `claude-icon-rounded.png` is the unmodified Claude icon from Anthropic's official press kit: <https://www.anthropic.com/news>
- `openai-official-ios-icon.png` is the unmodified official OpenAI/ChatGPT app icon published by OpenAI: <https://help.openai.com/en/articles/7905742-what-does-the-official-chatgpt-ios-app-icon-look-like>
- `deepseek-whale-icon.png` is the DeepSeek whale mark downloaded from DeepSeek's official site favicon: <https://www.deepseek.com/favicon.ico>
- `xai-official-icon.png` is the xAI mark from xAI's official site favicon (<https://x.ai/favicon.ico>).
- `grok-official-icon.png` is the Grok mark (white on black, as in the Grok app icon) rasterized from the `grok` SVG of LobeHub Icons (MIT License, <https://github.com/lobehub/lobe-icons>, <https://unpkg.com/@lobehub/icons-static-svg/icons/grok.svg>).
- `antigravity-official-icon.png` is Google Antigravity's official site icon (<https://antigravity.google/apple-touch-icon.png>).
- `cursor-official-icon.png` is Cursor's official site icon (<https://cursor.com/apple-touch-icon.png>).
- `opencode-official-icon.png` is OpenCode's official site icon (<https://opencode.ai/apple-touch-icon.png>).
- `openrouter-official-icon.png` is OpenRouter's official site favicon (<https://openrouter.ai/favicon.ico>).
- `fluent-clock-20-regular.png` (repository asset) is a rasterized copy of `ic_fluent_clock_20_regular` from Microsoft's Fluent UI System Icons: <https://github.com/microsoft/fluentui-system-icons>

The provider marks are used only to identify the services whose quota data is displayed. Anthropic, Claude, OpenAI, ChatGPT, DeepSeek, xAI, Grok, Google, Antigravity, Cursor, OpenCode, OpenRouter, and their marks are trademarks of their respective owners and do not imply endorsement.

## Statically linked Rust crates (`x86_64-pc-windows-msvc`)

Generated from `Cargo.lock` (`cargo tree --target x86_64-pc-windows-msvc -e normal --locked`):

- `adler2` v2.0.1 (`0BSD OR MIT OR Apache-2.0`)
- `aead` v0.5.2 (`MIT OR Apache-2.0`)
- `aes` v0.8.4 (`MIT OR Apache-2.0`)
- `aes-gcm` v0.10.3 (`Apache-2.0 OR MIT`)
- `async-compression` v0.4.55 (`MIT OR Apache-2.0`)
- `atomic-waker` v1.1.2 (`Apache-2.0 OR MIT`)
- `base64` v0.22.1, v0.23.1 (`MIT OR Apache-2.0`)
- `bitflags` v2.13.2 (`MIT OR Apache-2.0`)
- `block-buffer` v0.10.4 (`MIT OR Apache-2.0`)
- `bytes` v1.12.2 (`MIT`)
- `cfg-if` v1.0.5 (`MIT OR Apache-2.0`)
- `chrono` v0.4.46 (`MIT OR Apache-2.0`)
- `cipher` v0.4.4 (`MIT OR Apache-2.0`)
- `compression-codecs` v0.4.50 (`MIT OR Apache-2.0`)
- `compression-core` v0.4.34 (`MIT OR Apache-2.0`)
- `cpufeatures` v0.2.17 (`MIT OR Apache-2.0`)
- `crc32fast` v1.5.6 (`MIT OR Apache-2.0`)
- `crypto-common` v0.1.7 (`MIT OR Apache-2.0`)
- `ctr` v0.9.2 (`MIT OR Apache-2.0`)
- `digest` v0.10.7 (`MIT OR Apache-2.0`)
- `displaydoc` v0.2.7 (`MIT OR Apache-2.0`)
- `fdeflate` v0.3.7 (`MIT OR Apache-2.0`)
- `flate2` v1.1.11 (`MIT OR Apache-2.0`)
- `form_urlencoded` v1.2.3 (`MIT OR Apache-2.0`)
- `futures-channel` v0.3.34 (`MIT OR Apache-2.0`)
- `futures-core` v0.3.34 (`MIT OR Apache-2.0`)
- `futures-sink` v0.3.34 (`MIT OR Apache-2.0`)
- `futures-task` v0.3.34 (`MIT OR Apache-2.0`)
- `futures-util` v0.3.34 (`MIT OR Apache-2.0`)
- `generic-array` v0.14.7 (`MIT`)
- `getrandom` v0.2.17, v0.4.4 (`MIT OR Apache-2.0`)
- `ghash` v0.5.1 (`Apache-2.0 OR MIT`)
- `hex` v0.4.3 (`MIT OR Apache-2.0`)
- `http` v1.6.0 (`MIT OR Apache-2.0`)
- `http-body` v1.1.0 (`MIT`)
- `http-body-util` v0.1.5 (`MIT`)
- `httparse` v1.10.1 (`MIT OR Apache-2.0`)
- `hyper` v1.13.1 (`MIT`)
- `hyper-tls` v0.6.0 (`MIT OR Apache-2.0`)
- `hyper-util` v0.1.22 (`MIT`)
- `icu_collections` v2.4.0 (`Unicode-3.0`)
- `icu_locale_core` v2.4.0 (`Unicode-3.0`)
- `icu_normalizer` v2.4.0 (`Unicode-3.0`)
- `icu_normalizer_data` v2.4.0 (`Unicode-3.0`)
- `icu_properties` v2.4.0 (`Unicode-3.0`)
- `icu_properties_data` v2.4.0 (`Unicode-3.0`)
- `icu_provider` v2.4.0 (`Unicode-3.0`)
- `idna` v1.1.0 (`MIT OR Apache-2.0`)
- `idna_adapter` v1.2.2 (`Apache-2.0 OR MIT`)
- `inout` v0.1.4 (`MIT OR Apache-2.0`)
- `ipnet` v2.12.3 (`MIT OR Apache-2.0`)
- `itoa` v1.0.19 (`MIT OR Apache-2.0`)
- `libc` v0.2.192 (`MIT OR Apache-2.0`)
- `litemap` v0.8.3 (`Unicode-3.0`)
- `log` v0.4.35 (`MIT OR Apache-2.0`)
- `memchr` v2.8.4 (`Unlicense OR MIT`)
- `miniz_oxide` v0.8.9, v0.9.1 (`MIT OR Zlib OR Apache-2.0`)
- `mio` v1.2.6 (`MIT`)
- `native-tls` v0.2.18 (`MIT OR Apache-2.0`)
- `num-traits` v0.2.19 (`MIT OR Apache-2.0`)
- `opaque-debug` v0.3.1 (`MIT OR Apache-2.0`)
- `percent-encoding` v2.3.2 (`MIT OR Apache-2.0`)
- `pin-project-lite` v0.2.19 (`Apache-2.0 OR MIT`)
- `png` v0.18.1 (`MIT OR Apache-2.0`)
- `polyval` v0.6.2 (`Apache-2.0 OR MIT`)
- `potential_utf` v0.1.6 (`Unicode-3.0`)
- `proc-macro2` v1.0.107 (`MIT OR Apache-2.0`)
- `quote` v1.0.47 (`MIT OR Apache-2.0`)
- `rand_core` v0.6.4 (`MIT OR Apache-2.0`)
- `reqwest` v0.12.28 (`MIT OR Apache-2.0`)
- `rustls-pki-types` v1.16.0 (`MIT OR Apache-2.0`)
- `ryu` v1.0.23 (`Apache-2.0 OR BSL-1.0`)
- `schannel` v0.1.31 (`MIT`)
- `serde` v1.0.230 (`MIT OR Apache-2.0`)
- `serde_core` v1.0.230 (`MIT OR Apache-2.0`)
- `serde_derive` v1.0.230 (`MIT OR Apache-2.0`)
- `serde_json` v1.0.157 (`MIT OR Apache-2.0`)
- `serde_urlencoded` v0.7.1 (`MIT OR Apache-2.0`)
- `sha2` v0.10.9 (`MIT OR Apache-2.0`)
- `simd-adler32` v0.3.10 (`MIT`)
- `slab` v0.4.12 (`MIT`)
- `smallvec` v1.16.7 (`MIT OR Apache-2.0`)
- `socket2` v0.6.7 (`MIT OR Apache-2.0`)
- `stable_deref_trait` v1.2.1 (`MIT OR Apache-2.0`)
- `subtle` v2.6.1 (`BSD-3-Clause`)
- `syn` v2.0.119, v3.0.10 (`MIT OR Apache-2.0`)
- `sync_wrapper` v1.0.3 (`Apache-2.0`)
- `synstructure` v0.14.0 (`MIT`)
- `tinystr` v0.8.5 (`Unicode-3.0`)
- `tokio` v1.55.0 (`MIT`)
- `tokio-macros` v2.7.2 (`MIT`)
- `tokio-native-tls` v0.3.1 (`MIT`)
- `tokio-util` v0.7.20 (`MIT`)
- `tower` v0.5.3 (`MIT`)
- `tower-http` v0.6.11 (`MIT`)
- `tower-layer` v0.3.3 (`MIT`)
- `tower-service` v0.3.3 (`MIT`)
- `tracing` v0.1.45 (`MIT`)
- `tracing-core` v0.1.37 (`MIT`)
- `try-lock` v0.2.5 (`MIT`)
- `typenum` v1.20.1 (`MIT OR Apache-2.0`)
- `unicode-ident` v1.0.27 (`(MIT OR Apache-2.0) AND Unicode-3.0`)
- `universal-hash` v0.5.1 (`MIT OR Apache-2.0`)
- `url` v2.5.9 (`MIT OR Apache-2.0`)
- `utf_types` v1.0.0 (`Apache-2.0 OR MIT`)
- `utf8_iter` v1.1.0 (`Apache-2.0 OR MIT`)
- `uuid` v1.30.0 (`Apache-2.0 OR MIT`)
- `want` v0.3.2 (`MIT`)
- `webview2-com` v0.39.1 (`MIT`)
- `webview2-com-macros` v0.8.1 (`MIT`)
- `webview2-com-sys` v0.39.1 (`MIT`)
- `windows` v0.62.2 (`MIT OR Apache-2.0`)
- `windows-collections` v0.3.2 (`MIT OR Apache-2.0`)
- `windows-core` v0.62.2 (`MIT OR Apache-2.0`)
- `windows-future` v0.3.2 (`MIT OR Apache-2.0`)
- `windows-implement` v0.60.2 (`MIT OR Apache-2.0`)
- `windows-interface` v0.59.3 (`MIT OR Apache-2.0`)
- `windows-link` v0.2.1, v0.101.0 (`MIT OR Apache-2.0`)
- `windows-numerics` v0.3.1 (`MIT OR Apache-2.0`)
- `windows-result` v0.4.1 (`MIT OR Apache-2.0`)
- `windows-strings` v0.5.1 (`MIT OR Apache-2.0`)
- `windows-sys` v0.61.2 (`MIT OR Apache-2.0`)
- `windows-threading` v0.2.1 (`MIT OR Apache-2.0`)
- `writeable` v0.6.4 (`Unicode-3.0`)
- `yoke` v0.8.4 (`Unicode-3.0`)
- `yoke-derive` v0.8.4 (`Unicode-3.0`)
- `zerofrom` v0.1.8 (`Unicode-3.0`)
- `zerofrom-derive` v0.1.8 (`Unicode-3.0`)
- `zeroize` v1.9.2 (`Apache-2.0 OR MIT`)
- `zerotrie` v0.2.5 (`Unicode-3.0`)
- `zerovec` v0.11.9 (`Unicode-3.0`)
- `zerovec-derive` v0.11.7 (`Unicode-3.0`)
- `zmij` v1.0.23 (`MIT`)

## License texts

### MIT License

Applies to Fluent UI System Icons (`Copyright (c) 2020 Microsoft Corporation`), LobeHub Icons (`Copyright (c) LobeHub`), and MIT-licensed Rust crates listed above (by their respective copyright holders):

> Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

### BSD 3-Clause License (`subtle`)

Copyright (c) 2016-2017 Isis Agora Lovecruft, Henry de Valence. All rights reserved.

> Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:
>
> 1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
> 2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.
> 3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.
>
> THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

### Apache License, Version 2.0 (`sync_wrapper`, `ryu`, and dual-licensed crates)

Licensed under the Apache License, Version 2.0 (the "License"); you may not use these components except in compliance with the License. You may obtain a copy of the License at <http://www.apache.org/licenses/LICENSE-2.0>.

Unless required by applicable law or agreed to in writing, software distributed under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied. See the License for the specific language governing permissions and limitations under the License.

### Unicode License v3 (`icu_*`, `litemap`, `potential_utf`, `tinystr`, `unicode-ident`, `writeable`, `yoke`, `zerofrom`, `zerotrie`, `zerovec`)

Copyright © 1991-2026 Unicode, Inc. All rights reserved.

> UNICODE LICENSE V3
>
> COPYRIGHT AND PERMISSION NOTICE
>
> Copyright © 1991-2026 Unicode, Inc.
>
> NOTICE TO USER: Carefully read the following legal agreement. BY DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.
>
> Permission is hereby granted, free of charge, to any person obtaining a copy of data files and any associated documentation (the "Data Files") or software and any associated documentation (the "Software") to deal in the Data Files or Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, and/or sell copies of the Data Files or Software, and to permit persons to whom the Data Files or Software are furnished to do so, provided that either (a) this copyright and permission notice appear with all copies of the Data Files or Software, or (b) this copyright and permission notice appear in associated Documentation.
>
> THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF THIRD PARTY RIGHTS. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE BE LIABLE FOR ANY CLAIM, DAMAGES, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES, OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA FILES OR SOFTWARE.
>
> Except as contained in this notice, the name of a copyright holder shall not be used in advertising or otherwise to promote the sale, use or other dealings in these Data Files or Software without prior written authorization of the copyright holder.
