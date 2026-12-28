# CRAI Windows-Native Runtime Architecture

**Supported platform:** Windows 10/11 x64  
**Target toolchain:** Rust MSVC, Windows SDK, NVIDIA CUDA, Node.js 26, Python 3

## Runtime topology

| Component | Execution location | Interface |
|---|---|---|
| CRAI Backend | Windows workstation | Axum, `127.0.0.1:8080` |
| CRAI Frontend | Windows workstation | React/TypeScript |
| Generation LLM | Windows workstation | llama.cpp, `127.0.0.1:8081` |
| Embedding runtime | Windows workstation | `127.0.0.1:8082` |
| Independent Reviewer runtime | Windows workstation | `127.0.0.1:8083` |
| Independent Tester runtime | Windows workstation | `127.0.0.1:8084` |
| Asset Agent | Windows workstation | Native process and Windows Job Objects |
| Blender and Bevy validation | Windows workstation | Local executable/toolchain |

## Platform requirements

- All product processes, local model inference, asset production, and validation execute natively on Windows.
- Use Windows-native process lifecycle management and Job Objects for worker process-tree/resource controls.
- Keep model endpoints loopback-bound by default.
- Resolve model and workspace paths from explicit configuration; never hardcode a developer drive.
- Report active model identity, quantization, context size, runtime health, GPU availability, and errors from live runtime metadata.
- Keep generation and embedding independently health-checked, budgeted, and restartable.
- Never silently redirect local inference to a remote endpoint or substitute a remote model.

## CI requirements

GitLab verification jobs target a Windows x64 shell runner tagged `windows`. The runner must provide Rust MSVC and Windows SDK, Python 3, and Node.js 26. A missing runner is a configuration failure to resolve, not a reason to run product checks on a different operating system.

A successful compile does not prove CUDA inference, VRAM budgeting, Blender automation, or Bevy asset reload. Those require runtime tests on the target Windows workstation.

## Security boundary

Windows Job Objects enforce process-tree containment and resource ceilings. They are not filesystem or network sandboxes. Any feature that executes generated or untrusted code must fail closed until a Windows-native isolation mechanism is implemented and validated. Never execute generated code directly in the CRAI backend process.

## Change-control rule

New runtime providers, CI jobs, scripts, deployment artifacts, and documentation must target Windows-native execution. Cross-platform source compatibility may remain only where it protects file formats, protocols, or portable data contracts; it must not introduce a second product runtime.
