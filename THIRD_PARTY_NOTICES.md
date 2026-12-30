# Third-party notices

TinyDictate uses the following third-party software and model files. TinyDictate
is not affiliated with or endorsed by these projects.

## tinyasr and its models

- Project: <https://github.com/dkaraush/tinyasr>
- Pinned revision: `c2e03f26442ab2e4b9e14c3919a85eede2f86d84`
- License: Apache License 2.0. The full license text is in [LICENSE](LICENSE).
- The bundled model files `models/en-ru-uk.tzf`, `models/silero_vad.onnx` and
  `models/tinylid.bin` are copied unmodified from the pinned tinyasr revision
  at build time. `tinylid` is the spoken-language identification model shipped
  by tinyasr.

## Silero VAD

- Project: <https://github.com/snakers4/silero-vad>
- The `silero_vad.onnx` model is used for voice activity detection inside tinyasr.
- License: MIT

```text
MIT License

Copyright (c) 2020-present Silero Team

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

## YODAS v3

The tinyasr models were trained primarily on YODAS v3 (ESPnet, CC BY 3.0), a
corpus of Creative Commons-licensed YouTube audio. See the tinyasr README and
the [YODAS v3 dataset card](https://huggingface.co/datasets/espnet/yodas3) for
per-source attribution.

- Dataset: <https://huggingface.co/datasets/espnet/yodas3>
- License: <https://creativecommons.org/licenses/by/3.0/>

## Roboto

- Project: <https://fonts.google.com/specimen/Roboto>
- License: Apache License 2.0
- Used through `@fontsource/roboto`.

## Material Symbols

- Project: <https://fonts.google.com/icons>
- License: Apache License 2.0
- The microphone glyph is used in the application icon and the overlay.

## Other dependencies

Tauri, wry, tao, cpal, rubato, arboard, uiautomation, the `windows` crate and
the remaining Rust and npm packages are distributed under their respective
licenses. Exact versions are recorded in `Cargo.lock` and `package-lock.json`.
