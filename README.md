
## Knowledge source workflow (2026-12-04 inventory)

The local file inventory confirms that Engineering, Blender Manual, glTF and Bevy v0.20.1 collections already exist. Their one-time download scripts have been removed to prevent rerunning completed collection jobs. The existing source trees and manifests are not deleted.

- Run \`scripts/Download-CRAIIntelligenceKnowledge.ps1\` only when the missing LLVM-IR, Capstone, angr, Ghidra or Rust-Atomics-and-Locks references are needed. Existing Rustc-Dev-Guide and Tokio sources are reused under \`Sources\Rust\`.
- Run \`scripts/Download-AssetKnowledge.ps1\` only when the missing MPFB binary asset packs are needed. It does not clone Blender Manual or Bevy and reuses the existing MPFB2 and Blender Python API files.
- Run \`scripts/Sync-CRAIKnowledge.ps1\` separately to perform Embedding preflight and incremental Knowledge Sync over the existing local source tree. It does not download, clone, update or delete source repositories.

Routine Sync never invokes FullRebuild and never removes local Knowledge, Generation or Checkpoint data. File presence in the inventory is not proof of extraction, chunking, embedding or retrieval completion.
