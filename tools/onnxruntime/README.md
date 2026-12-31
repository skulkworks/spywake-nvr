# ONNX Runtime for the Linux server

`fetch.sh [FOLDER]` puts the two libraries the Linux server detects with into a folder (default `.tools/onnxruntime/lib`), taken unchanged from Microsoft's wheels on pypi.org, each checked against a pinned SHA-256, with their licence, their third-party notices and `onnxruntime-SOURCES.txt`. Ship all five files together, as `lib/` beside the program; `SPYWAKE_LIB_DIR` can name another folder. x86-64 with glibc 2.28 or later.

| File | Version | Size |
| --- | --- | --- |
| `libonnxruntime.so` | 1.32.0 | 34.8 MB |
| `libonnxruntime_providers_webgpu.so` | 0.6.0, marked beta | 17.4 MB |

The server is never linked with them. Without them it starts, records and shows video, and its health says that nothing is detected and why. Without the second it detects on the processor.

**Telemetry.** These builds send the machine's processor, memory, system and a kept device ID, and figures about each model, to Microsoft over HTTPS unless `ORT_DISABLE_TELEMETRY=1` is in the environment before they start (their `Privacy.md`; `onnxruntime/core/platform/telemetry_1ds.cc`). The server sets it first thing in `main`, and refuses to open the library without it. Anything else that loads this library has to set it too.

**MPL-2.0.** Both are MIT and carry one component under the Mozilla Public License 2.0: Eigen 5.0.1, a mathematics library, with two small patches of Microsoft's. We change nothing; the notices are shipped and `onnxruntime-SOURCES.txt` says where the source is.
