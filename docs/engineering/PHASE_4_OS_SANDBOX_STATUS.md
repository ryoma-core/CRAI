# Phase 4: Asset Agent OS Sandbox Status

Updated: 2026-12-04

## Objective

Introduce a deny-by-default worker boundary for Blender and approved toolchain processes. Resource ceilings (Windows Job Objects and Linux RLIMIT/cgroup discovery) remain separate from filesystem and network policy.

## Implemented source slice

### Linux x86_64 and aarch64

- Strict mode is opt-in through `CRAI_ASSET_SANDBOX_MODE=required` (alias: `strict`). Default `resource` mode preserves the existing quota-only behavior. Strict mode refuses EUID 0 and requires an unprivileged Asset Agent account.
- Landlock ABI v5 is a hard requirement. The ruleset handles filesystem rights through `IoctlDev` and TCP bind/connect rights. Unsupported kernels or policy-construction failures prevent worker launch.
- Strict mode requires an explicit worker working directory and refuses to fall back to the Asset Agent's own current directory. The worker working directory is writable. Explicit read and write grants are canonicalized, must exist, and cannot point at the filesystem root. Writable system roots are rejected.
- Read-only project inputs are passed to Blender background jobs through `CRAI_ASSET_SANDBOX_READ_PATHS`, preserving any operator-provided read grants.
- Writable grants omit device-node creation, FIFO/socket creation, and device ioctl rights. Execution rights are represented separately from ordinary write access. GPU ioctl access is denied by default and can be granted only to validated DRM, NVIDIA, or `/dev/kfd` character devices through `CRAI_ASSET_SANDBOX_DEVICE_PATHS`. This is an explicit kernel-driver attack-surface tradeoff and must remain opt-in.
- Landlock's read-only directory profile includes Execute to support directory traversal. Read-grant roots must therefore be treated as trusted input/runtime roots, not arbitrary untrusted directories.
- Seccomp rejects socket creation and common socket I/O/control syscalls, io_uring submission, pidfd-based descriptor duplication and signaling, process signaling, ptrace, process_vm access, mount/namespace changes, BPF, kernel module operations, keyring operations, and other privileged kernel-management syscalls. Parent-side Job Object/process-group control owns worker cancellation. The filter checks the syscall architecture and rejects x32/compat ABI paths. The parent Asset Agent retains its backend connection.
- Strict mode clears the inherited environment and forwards an explicit allowlist; ambient cloud credentials, registry tokens, SSH-agent variables, runtime-directory handles, and dynamic-loader injection variables are not inherited. `HOME` and XDG config/data/cache roots are moved into the job workspace. Cargo is forced offline and temporary/cache writes are redirected into the job workspace.
- Root-level workspace `.env*`, `.npmrc`, `.yarnrc.yml`, `.netrc`, `.git-credentials`, `.pypirc`, `.cargo/config*`/credentials, `.git/config`, `.docker/config.json`, `.aws/credentials`, and `.azure/credentials` files plus user Cargo configuration are checked for common credential markers and URL userinfo. This is a heuristic, not a complete secret scanner; granted project roots remain trusted inputs.
- Strict mode is headless-only. Interactive Blender review is rejected because GUI socket access is denied.
- Existing CPU, memory, file-descriptor, core-dump, and process-group controls remain in place.
- Blender version discovery now uses the same sandboxed spawn wrapper. Toolchain/Bevy cancellation and timeout terminate the attached Job Object/process group instead of launching an unsandboxed `taskkill.exe` helper.
- Unit tests cover strict-mode parsing, non-root enforcement, explicit working-directory enforcement, interactive-Blender rejection, environment/credential filtering and HOME/XDG relocation, system read/write root rejection, workspace secret preflight, credential-store and symlink-resolved grant validation, GPU device-path validation, write-right exclusions, seccomp network/signal/privileged-syscall filter construction, actual socket/signal denial and filesystem/procfs confidentiality child-process tests when supported, and Linux process-tree termination. Runtime child-process tests intentionally skip under EUID 0 because strict mode refuses root.

### Windows

- Existing Job Object CPU, memory, active-process and process-tree controls remain enabled.
- `CRAI_ASSET_SANDBOX_MODE=required` fails closed. It does not launch a worker while Windows filesystem/network isolation is unavailable.
- AppContainer/restricted-token process creation and its runtime validation remain open work. Job Objects are not represented as a filesystem/network sandbox.

## Security boundary and known limitations

- Landlock plus seccomp is not a container boundary. It does not provide separate mount, user, PID, or network namespaces.
- Linux strict mode requires Landlock ABI v5 (Linux 6.10 or an equivalent backport) and seccomp filter installation permission.
- Filesystem read grants for system/runtime directories necessarily include directory traversal rights; those roots are intentionally kept narrower than the entire filesystem.
- Strict mode denies socket syscalls rather than providing a configurable network allowlist. A future policy layer can introduce narrowly scoped destinations only after threat-model review.
- Toolchain jobs may require dependencies to be pre-cached because network access is denied. Cargo credential files and Cargo Git dependency caches are not granted to worker processes by default; use vendored/local dependencies or an explicitly reviewed read grant.
- Windows strict mode remains unavailable until an AppContainer or equivalent restricted process launcher is implemented and tested on Windows.

## Validation status

Source-level tests have been added, but they have **not yet been executed against the current HEAD** (`22df96f28860735cfab245e3a2c6d9d1a64c6fad` at this record update).

A manual API pipeline was attempted on 2026-12-04:
- Pipeline: [3151687072](https://gitlab.com/jim186918/CRAI/-/pipelines/3151687072)
- Tested SHA: `954b59a7daf06838b30169f5a8a9ec74b85e6061`
- Result: `failed` before any runner started.
- Backend, Asset Agent, and Frontend jobs all report `ci_quota_exceeded`; no test artifacts or runner logs were produced.
- This is a CI quota rejection, not a code-test failure. The current HEAD is newer than this attempted pipeline and remains unverified.

Push pipelines for subsequent `[skip ci]` commits are skipped and are not validation evidence.

Required validation:
1. Linux: `cargo fmt --manifest-path asset-agent/Cargo.toml -- --check`
2. Linux: `cargo test --manifest-path asset-agent/Cargo.toml`
3. Linux: `cargo check --manifest-path asset-agent/Cargo.toml`
4. Windows GNU target compile: `cargo check --manifest-path asset-agent/Cargo.toml --tests --target x86_64-pc-windows-gnu`
5. Windows workstation runtime tests for Job Object behavior and, after implementation, AppContainer filesystem/network isolation.
6. Target Linux host strict-mode Blender → GLB → Bevy E2E, plus a toolchain job with network denied.

Record exact commit SHA, command, exit code, and log artifact. Do not treat an unsupported-kernel skip as proof of Landlock enforcement.
