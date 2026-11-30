use axum::{extract::Path, Json};
use serde_json::{json, Value};

struct DomainPack {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    focus: &'static [&'static str],
    source_policy: &'static [&'static str],
    evaluation: &'static [&'static str],
    instructions: &'static str,
}

const PACKS: &[DomainPack] = &[
    DomainPack {
        id: "windows-internals", name: "Windows Internals",
        description: "Windows process, memory, object manager, I/O, security and directory services.",
        focus: &["process and thread lifecycle", "virtual memory and kernel objects", "I/O manager and drivers", "LSASS, authentication and Active Directory"],
        source_policy: &["Prefer Microsoft Learn, Windows driver documentation and official protocol specifications.", "Record Windows build, Server/client edition and architecture.", "Separate documented API contracts from reverse-engineered implementation details."],
        evaluation: &["API and structure correctness", "version/build applicability", "security boundary reasoning", "reproducible diagnostic steps"],
        instructions: "For Windows internals, identify the Windows build and edition when behavior may vary. Distinguish documented contracts from implementation observations. Explain the relevant user/kernel boundary and security implications. Prefer Microsoft documentation and protocol specifications; never invent undocumented structure offsets."
    },
    DomainPack {
        id: "linux-systems", name: "Linux Systems",
        description: "Linux kernel, system programming, networking, filesystems and service operations.",
        focus: &["kernel and syscall behavior", "process, memory and scheduling", "network stack and sockets", "filesystems, systemd and observability"],
        source_policy: &["Prefer kernel.org documentation, man-pages and distribution vendor documentation.", "Record kernel version, distribution and architecture.", "Separate POSIX guarantees from Linux-specific behavior."],
        evaluation: &["kernel-version accuracy", "command safety", "syscall and ABI correctness", "failure diagnosis"],
        instructions: "For Linux system work, distinguish POSIX behavior from Linux-specific implementation. Ask for or infer cautiously the kernel version, distribution and architecture. Explain privilege, namespace and capability boundaries. Mark destructive commands and provide read-only verification first."
    },
    DomainPack {
        id: "cpp-rust", name: "C++ and Rust Engineering",
        description: "Systems programming, language semantics, memory, concurrency, ABI and build systems.",
        focus: &["ownership, lifetimes and memory safety", "C++ object model and RAII", "concurrency and synchronization", "FFI, ABI and build tooling"],
        source_policy: &["Prefer ISO C++ drafts, cppreference, The Rust Reference and official compiler documentation.", "Record language edition, compiler and target triple.", "Treat compiler diagnostics and minimal reproductions as primary evidence."],
        evaluation: &["semantic correctness", "memory and lifetime safety", "concurrency correctness", "ABI and portability"],
        instructions: "For C++ and Rust, state the language edition, compiler and target assumptions. Explain ownership, lifetime, aliasing, synchronization and ABI effects. Do not equate Rust safety with absence of logic or FFI hazards. Prefer minimal compilable examples and identify undefined behavior explicitly."
    },
    DomainPack {
        id: "graphics-rendering", name: "Graphics and Rendering",
        description: "Rendering architecture, GPU resources, pipelines, shaders and graphics APIs.",
        focus: &["GPU pipeline and synchronization", "resource lifetime and descriptors", "render graph and frame scheduling", "CPU/GPU profiling"],
        source_policy: &["Prefer Khronos, Microsoft DirectX, GPU vendor and engine-maintained documentation.", "Record API, shader model, GPU vendor and driver.", "Separate API guarantees from vendor-specific behavior."],
        evaluation: &["pipeline correctness", "resource synchronization", "GPU compatibility", "performance evidence"],
        instructions: "For graphics work, identify the API (Vulkan, Direct3D, OpenGL or WebGPU), shader language/version, GPU and driver when relevant. Distinguish CPU and GPU synchronization. Do not assume resource lifetime or barriers are interchangeable across APIs."
    },
    DomainPack {
        id: "blender", name: "Blender Engineering",
        description: "Blender Python automation, scene graph, mesh data, modifiers and asset pipelines.",
        focus: &["bpy API and context", "Object and Collection hierarchy", "mesh data and modifiers", "automation and export pipelines"],
        source_policy: &["Prefer Blender API documentation and release notes.", "Record Blender version and background/UI execution mode.", "Distinguish operator context requirements from direct data API operations."],
        evaluation: &["version-specific API validity", "scene hierarchy integrity", "idempotent automation", "export artifact checks"],
        instructions: "For Blender scripting, establish the Blender version and whether execution is in UI or background mode. Prefer direct bpy.data operations when possible; operators may require a valid context. Make scripts idempotent and verify object names, collections, transforms and exported artifacts."
    },
    DomainPack {
        id: "bevy-unreal", name: "Bevy and Unreal Engine",
        description: "Game-engine architecture, ECS, gameplay systems, assets, networking and tooling.",
        focus: &["Bevy ECS and schedules", "Unreal Actors, Components and reflection", "asset lifecycle and serialization", "networking and multiplayer authority"],
        source_policy: &["Prefer official Bevy and Unreal documentation and versioned release notes.", "Record engine version, Rust edition or Unreal toolchain.", "Identify plugin and platform dependencies."],
        evaluation: &["engine-version compatibility", "lifecycle and scheduling correctness", "network authority and replication", "asset pipeline reproducibility"],
        instructions: "For Bevy and Unreal, identify exact engine version and plugin/toolchain versions. Explain lifecycle, scheduling and ownership boundaries. For multiplayer, distinguish client prediction from server authority. Avoid assuming APIs from a different engine release."
    },
    DomainPack {
        id: "shader-engineering", name: "Shader Engineering",
        description: "GLSL, HLSL and WGSL syntax, shader stages, bindings and GPU interfaces.",
        focus: &["vertex, fragment and compute stages", "resource bindings and layouts", "shader compilation and validation", "cross-API portability"],
        source_policy: &["Prefer Khronos GLSL specifications, Microsoft HLSL documentation and W3C WebGPU/WGSL specifications.", "Record language version, target API and shader compiler.", "Validate stage interfaces and binding layouts against the host pipeline."],
        evaluation: &["syntax and type validity", "stage interface compatibility", "binding/resource correctness", "target compiler compatibility"],
        instructions: "For shader work, identify language/version, target API, shader stage and compiler. Validate resource bindings against host pipeline layouts. Explain portability limits and never assume GLSL, HLSL and WGSL binding semantics are identical."
    },
    DomainPack {
        id: "identity-directory", name: "Identity and Directory Services",
        description: "Active Directory, Microsoft Entra ID, Kerberos, LDAP, DNS, hybrid identity and recovery.",
        focus: &["AD DS topology, replication and FSMO", "Kerberos, LDAP and DNS", "Entra ID and hybrid identity", "Quest RMAD/FRC, Identity Defense and Change Auditor", "directory backup, recovery and privileged access"],
        source_policy: &["Prefer Microsoft Learn, MS protocol specifications and vendor recovery documentation.", "Use Quest product manuals and release notes for RMAD, Forest Recovery Console, Identity Defense and Change Auditor.", "Record forest/domain functional levels, OS build and product versions.", "Separate AD DS behavior from Entra ID cloud control-plane behavior and Quest-specific workflows."],
        evaluation: &["protocol and replication correctness", "version and topology applicability", "Quest product/version correctness", "recovery safety", "least-privilege impact"],
        instructions: "For identity work, distinguish AD DS, Entra ID and hybrid synchronization. Record domain/forest functional levels, DC operating systems and relevant product versions. Explain DNS, Kerberos, LDAP and replication dependencies. When Quest products are involved, identify RMAD, Forest Recovery Console, Identity Defense or Change Auditor versions and separate Quest workflow from native Microsoft behavior. For recovery, require a validated backup and explicit rollback plan before destructive operations."
    },
    DomainPack {
        id: "networking", name: "Networking and Protocol Engineering",
        description: "TCP/IP, DNS, routing, TLS, sockets, packet analysis and distributed connectivity.",
        focus: &["TCP state and connection lifecycle", "DNS resolution and routing", "TLS handshake and certificate validation", "sockets, packet capture and latency"],
        source_policy: &["Prefer RFCs, IETF drafts where relevant, vendor protocol docs and man-pages.", "Record OS, network topology, address family and protocol versions.", "Use packet traces and command output as primary diagnostic evidence."],
        evaluation: &["protocol-state accuracy", "layer-by-layer fault isolation", "IPv4/IPv6 correctness", "reproducible diagnostics"],
        instructions: "For networking, identify the failing layer and distinguish name resolution, routing, transport, TLS and application behavior. Record IPv4/IPv6, ports, proxy/NAT and OS details. Prefer packet captures and command output over assumptions; never invent packet fields or protocol states."
    },
    DomainPack {
        id: "security-engineering", name: "Security Engineering",
        description: "Threat modeling, authentication, authorization, secure storage, auditing and incident response.",
        focus: &["trust boundaries and threat models", "authentication and authorization", "secrets and cryptographic storage", "audit integrity and incident response"],
        source_policy: &["Prefer NIST, OWASP, IETF and platform security documentation.", "State threat assumptions and attacker capabilities.", "Distinguish preventive, detective and recovery controls."],
        evaluation: &["threat coverage", "least privilege", "secure failure behavior", "auditability and recovery"],
        instructions: "For security engineering, state the threat model and trust boundaries. Distinguish authentication from authorization, and identify privilege escalation paths. Prefer deny-by-default, least privilege, auditable changes and safe failure. Do not claim a design is secure without tests and deployment controls."
    },
    DomainPack {
        id: "ai-knowledge-systems", name: "AI and Knowledge Systems",
        description: "Local LLM serving, RAG, extraction, chunking, embeddings, retrieval and evaluation.",
        focus: &["model serving and context budgeting", "document extraction and chunking", "hybrid/vector retrieval and reranking", "operator-provided evaluation datasets and metrics"],
        source_policy: &["Prefer official model, runtime, framework and benchmark documentation.", "Record model revision, quantization, context length and embedding model.", "Keep source provenance and evaluation datasets reproducible."],
        evaluation: &["Recall@K, Precision@K, MRR and nDCG", "citation/evidence correctness", "latency and memory budget", "regression against a fixed dataset"],
        instructions: "For local AI and RAG, identify the model, quantization, context window, embedding model and retrieval pipeline. Separate retrieval quality from generation quality. Evaluate changes against the same versioned dataset and report latency, memory and evidence/citation correctness. Never treat plausible generation as proof of retrieval."
    },
];

fn as_value(pack: &DomainPack) -> Value {
    json!({
        "id": pack.id, "name": pack.name, "description": pack.description,
        "focus": pack.focus, "source_policy": pack.source_policy,
        "evaluation": pack.evaluation, "instructions": pack.instructions
    })
}

pub async fn evaluate_routing() -> Json<Value> {
    let cases = [
        (
            "windows",
            "Win32 CreateProcess process internals",
            "windows-internals",
        ),
        ("linux", "Linux systemd syscall scheduling", "linux-systems"),
        ("cpp-rust", "Rust ownership and C++ RAII", "cpp-rust"),
        (
            "graphics",
            "GPU pipeline rendering architecture",
            "graphics-rendering",
        ),
        ("blender", "Blender bpy scene collection", "blender"),
        ("bevy", "Bevy ECS schedule and systems", "bevy-unreal"),
        (
            "shader",
            "WGSL shader resource binding",
            "shader-engineering",
        ),
        (
            "identity",
            "Active Directory Kerberos replication",
            "identity-directory",
        ),
        (
            "networking",
            "TCP DNS TLS socket troubleshooting",
            "networking",
        ),
        (
            "security",
            "OWASP threat model authorization",
            "security-engineering",
        ),
        (
            "ai-knowledge",
            "RAG embeddings retrieval chunking",
            "ai-knowledge-systems",
        ),
    ];
    let results: Vec<Value> = cases.iter().map(|(id, question, expected)| {
        let actual = context_for_question(question)
            .and_then(|context| PACKS.iter().find(|pack| context.contains(pack.name)).map(|pack| pack.id))
            .unwrap_or("none");
        json!({"case":id,"question":question,"expected":expected,"actual":actual,"passed":actual==*expected})
    }).collect();
    let passed = results.iter().filter(|item| item["passed"] == true).count();
    Json(json!({
        "suite":"domain-routing-smoke-v1",
        "scope":"Deterministic keyword router only; does not evaluate LLM answer quality.",
        "total":results.len(),"passed":passed,"failed":results.len()-passed,
        "accuracy":passed as f64 / results.len() as f64,"results":results
    }))
}

#[cfg(test)]
mod routing_tests {
    use super::context_for_question;

    #[test]
    fn routes_identity_and_directory_questions() {
        assert!(
            context_for_question("Active Directory Kerberos replication")
                .unwrap()
                .contains("Identity and Directory Services")
        );
    }
    #[test]
    fn routes_network_and_security_questions() {
        assert!(context_for_question("TCP DNS TLS sockets")
            .unwrap()
            .contains("Networking"));
        assert!(context_for_question("OWASP threat model authorization")
            .unwrap()
            .contains("Security Engineering"));
    }
    #[test]
    fn routes_ai_knowledge_questions() {
        assert!(context_for_question("RAG embeddings retrieval chunking")
            .unwrap()
            .contains("AI and Knowledge Systems"));
    }
}

pub async fn list_domains() -> Json<Value> {
    Json(json!({"domains": PACKS.iter().map(as_value).collect::<Vec<_>>(), "count": PACKS.len()}))
}

pub async fn get_domain(
    Path(id): Path<String>,
) -> Result<Json<Value>, (axum::http::StatusCode, Json<Value>)> {
    let pack = PACKS.iter().find(|pack| pack.id == id).ok_or_else(|| {
        (
            axum::http::StatusCode::NOT_FOUND,
            Json(json!({"error":"Domain pack not found"})),
        )
    })?;
    Ok(Json(as_value(pack)))
}

/// Selects a single relevant pack using explicit domain terms. This is guidance
/// injection only; it does not claim the model has acquired specialist skills.
pub fn contexts_for_question(question: &str) -> Vec<String> {
    let q = question.to_lowercase();
    let rules: [(&str, &[&str]); 11] = [
        (
            "identity-directory",
            &[
                "active directory",
                "entra id",
                "kerberos",
                "ldap",
                "domain controller",
                "repadmin",
                "rmad",
                "identity defense",
                "hybrid identity",
            ],
        ),
        (
            "networking",
            &[
                "tcp",
                "udp",
                "dns",
                "tls",
                "socket",
                "routing",
                "wireshark",
                "ipv4",
                "ipv6",
            ],
        ),
        (
            "security-engineering",
            &[
                "threat model",
                "owasp",
                "nist",
                "authorization",
                "authentication",
                "cryptography",
                "security audit",
                "least privilege",
            ],
        ),
        (
            "ai-knowledge-systems",
            &[
                "rag",
                "retrieval",
                "embedding",
                "llama.cpp",
                "qwen",
                "chunking",
                "reranking",
                "evaluation dataset",
            ],
        ),
        (
            "windows-internals",
            &[
                "windows",
                "win32",
                "nt kernel",
                "powershell",
                "lsass",
                "ntdll",
                "ntoskrnl",
            ],
        ),
        (
            "linux-systems",
            &["linux", "systemd", "syscall", "epoll", "posix"],
        ),
        (
            "cpp-rust",
            &[
                "c++",
                "rust",
                "cargo",
                "ownership",
                "borrow checker",
                "cmake",
            ],
        ),
        ("blender", &["blender", "bpy", "mesh", "collection"]),
        (
            "bevy-unreal",
            &["bevy", "unreal", "ue5", "ecs", "actor component"],
        ),
        (
            "shader-engineering",
            &[
                "wgsl", "hlsl", "glsl", "shader", "vulkan", "direct3d", "opengl",
            ],
        ),
        (
            "graphics-rendering",
            &["rendering", "render graph", "gpu pipeline", "graphics api"],
        ),
    ];
    rules
        .iter()
        .filter(|(_, terms)| terms.iter().any(|term| q.contains(term)))
        .take(3)
        .filter_map(|(id, _)| PACKS.iter().find(|pack| pack.id == *id))
        .map(|pack| {
            format!(
                "\n\n[CRAI Domain Guidance: {}]\n{}\n",
                pack.name, pack.instructions
            )
        })
        .collect()
}

pub fn context_for_question(question: &str) -> Option<String> {
    contexts_for_question(question).into_iter().next()
}

#[cfg(test)]
mod multi_domain_tests {
    use super::contexts_for_question;

    #[test]
    fn combines_relevant_domains_without_exceeding_budget() {
        let contexts = contexts_for_question("Rust Vulkan GPU pipeline");
        assert!(contexts.len() >= 2);
        assert!(contexts.len() <= 3);
        assert!(contexts
            .iter()
            .any(|context| context.contains("C++ and Rust Engineering")));
        assert!(contexts
            .iter()
            .any(|context| context.contains("Shader Engineering")));
        assert!(contexts
            .iter()
            .any(|context| context.contains("Graphics and Rendering")));
    }

    #[test]
    fn all_eleven_domain_routing_golden_cases_match_expected_packs() {
        let cases = [
            ("Win32 CreateProcess process internals", "Windows Internals"),
            ("Linux systemd syscall scheduling", "Linux Systems"),
            ("Rust ownership and C++ RAII", "C++ and Rust Engineering"),
            (
                "GPU pipeline rendering architecture",
                "Graphics and Rendering",
            ),
            ("Blender bpy scene collection", "Blender Engineering"),
            ("Bevy ECS schedule and systems", "Bevy and Unreal Engine"),
            ("WGSL shader resource binding", "Shader Engineering"),
            (
                "Active Directory Kerberos replication",
                "Identity and Directory Services",
            ),
            (
                "TCP DNS TLS socket troubleshooting",
                "Networking and Protocol Engineering",
            ),
            ("OWASP threat model authorization", "Security Engineering"),
            (
                "RAG embeddings retrieval chunking",
                "AI and Knowledge Systems",
            ),
        ];
        for (question, expected_name) in cases {
            let contexts = contexts_for_question(question);
            assert!(
                contexts
                    .iter()
                    .any(|context| context.contains(expected_name)),
                "question={question:?} expected domain={expected_name:?} actual={contexts:?}"
            );
        }
    }

    #[test]
    fn does_not_route_generic_questions() {
        assert!(contexts_for_question("오늘 점심 뭐 먹을까?").is_empty());
    }
}
