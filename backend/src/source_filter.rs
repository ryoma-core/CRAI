use std::path::Path;
use walkdir::DirEntry;

const EXCLUDED_DIRS: &[&str] = &[
    ".git",
    ".crai",
    "target",
    "node_modules",
    "build",
    "dist",
    ".venv",
    "venv",
    "__pycache__",
];

const SUPPORTED_EXTENSIONS: &[&str] = &[
    "md", "txt", "adoc", "rst", "rs", "c", "cpp", "h", "hpp", "py", "js", "jsx", "mjs", "cjs",
    "ts", "tsx", "mts", "cts", "go", "java", "cs", "ps1", "sh", "toml", "yaml", "yml", "json", "s",
    "asm", "inc",
];

const CATALOG_EXTENSIONS: &[&str] = &[
    "md", "pdf", "txt", "adoc", "html", "rst", "rtf", "rs", "c", "cpp", "h", "hpp", "py", "js",
    "ts", "tsx", "jsx", "mjs", "cjs", "mts", "cts", "go", "java", "cs", "asm", "s", "ps1", "sh",
    "toml", "yaml", "yml", "json",
];

pub fn is_catalog_extension(extension: &str) -> bool {
    CATALOG_EXTENSIONS
        .iter()
        .any(|supported| extension.eq_ignore_ascii_case(supported))
}
const METADATA_FILES: &[&str] = &[
    ".openpublishing.redirection.json",
    "toc.yml",
    "toc.yaml",
    ".renames.txt",
];

pub fn is_supported_extension(extension: &str) -> bool {
    SUPPORTED_EXTENSIONS
        .iter()
        .any(|supported| extension.eq_ignore_ascii_case(supported))
}

pub fn is_supported_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(is_supported_extension)
}

pub fn is_metadata_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return true;
    };

    METADATA_FILES
        .iter()
        .any(|metadata| name.eq_ignore_ascii_case(metadata))
}

fn is_excluded_relative_dir(relative: &Path) -> bool {
    let components: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();

    if components
        .iter()
        .any(|component| EXCLUDED_DIRS.iter().any(|excluded| component == excluded))
    {
        return true;
    }

    // NASM regression fixtures are not general knowledge documents.
    components
        .windows(3)
        .any(|window| window[0] == "assembly" && window[1] == "nasm" && window[2] == "travis")
}

pub fn should_visit(entry: &DirEntry, source_root: &Path) -> bool {
    if !entry.file_type().is_dir() {
        return true;
    }

    let Ok(relative) = entry.path().strip_prefix(source_root) else {
        return false;
    };

    !is_excluded_relative_dir(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_crai_directory_is_excluded_from_project_scans() {
        assert!(is_excluded_relative_dir(Path::new(".crai/assets/sha256")));
        assert!(is_excluded_relative_dir(Path::new("src/.crai/jobs")));
    }

    #[test]
    fn catalog_extensions_include_document_formats() {
        assert!(is_catalog_extension("pdf"));
        assert!(is_catalog_extension("html"));
        assert!(is_catalog_extension("rtf"));
        assert!(is_catalog_extension("PDF"));

        assert!(!is_catalog_extension("png"));
        assert!(!is_catalog_extension("mp4"));
    }
    #[test]
    fn supported_extensions_are_case_insensitive() {
        assert!(is_supported_extension("rs"));
        assert!(is_supported_extension("RS"));
        assert!(is_supported_extension("ASM"));
        assert!(is_supported_extension("inc"));
        for extension in ["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts"] {
            assert!(is_supported_extension(extension), "missing {extension}");
        }
    }

    #[test]
    fn unsupported_extensions_are_rejected() {
        assert!(!is_supported_extension("png"));
        assert!(!is_supported_extension("pdf"));
        assert!(!is_supported_extension("mp4"));
        assert!(!is_supported_extension("lock"));
    }

    #[test]
    fn metadata_files_are_detected() {
        assert!(is_metadata_path(Path::new("toc.yml")));
        assert!(is_metadata_path(Path::new("TOC.YAML")));
        assert!(is_metadata_path(Path::new(".renames.txt")));
        assert!(!is_metadata_path(Path::new("README.md")));
    }

    #[test]
    fn common_build_directories_are_excluded() {
        assert!(is_excluded_relative_dir(Path::new("Rust/target")));
        assert!(is_excluded_relative_dir(Path::new("Project/node_modules")));
        assert!(is_excluded_relative_dir(Path::new("Python/.venv")));
    }

    #[test]
    fn nasm_travis_is_excluded() {
        assert!(is_excluded_relative_dir(Path::new("Assembly/NASM/travis")));

        assert!(is_excluded_relative_dir(Path::new("assembly/nasm/TRAVIS")));
    }

    #[test]
    fn useful_source_directories_are_preserved() {
        assert!(!is_excluded_relative_dir(Path::new("Bevy-Engine/examples")));

        assert!(!is_excluded_relative_dir(Path::new("Bevy-Engine/tests")));

        assert!(!is_excluded_relative_dir(Path::new("Assembly/NASM/test")));
    }
}
