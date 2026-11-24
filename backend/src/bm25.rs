use std::collections::{HashMap, HashSet};

const DEFAULT_K1: f64 = 1.5;
const DEFAULT_B: f64 = 0.75;

// Query/document scoring weights.
const COVERAGE_WEIGHT: f64 = 2.0;
const EXACT_PHRASE_WEIGHT: f64 = 2.5;
const IDENTIFIER_WEIGHT: f64 = 2.0;
const RARE_TERM_WEIGHT: f64 = 0.35;
const MIN_SCORE: f64 = 0.0;

#[derive(Debug, Clone)]
pub struct Bm25Document {
    pub id: String,
    pub content: String,
}

#[derive(Debug)]
struct IndexedDocument {
    document_id: String,
    content: Option<String>,
    document_length: usize,
    normalized_content: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct Posting {
    document_index: usize,
    term_frequency: usize,
}

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub document_id: String,
    pub content: String,
    pub score: f64,
}

#[derive(Debug)]
pub struct Bm25Index {
    documents: Vec<IndexedDocument>,
    document_frequencies: HashMap<String, usize>,
    inverted_index: HashMap<String, Vec<Posting>>,
    average_document_length: f64,
    total_document_length: usize,
    k1: f64,
    b: f64,
}

impl Bm25Index {
    pub fn new() -> Self {
        Self {
            documents: Vec::new(),
            document_frequencies: HashMap::new(),
            inverted_index: HashMap::new(),
            average_document_length: 0.0,
            total_document_length: 0,
            k1: DEFAULT_K1,
            b: DEFAULT_B,
        }
    }

    pub fn with_parameters(k1: f64, b: f64) -> Self {
        Self {
            k1: k1.max(0.1),
            b: b.clamp(0.0, 1.0),
            ..Self::new()
        }
    }

    pub fn add_documents(&mut self, documents: Vec<Bm25Document>) {
        self.add_documents_with_content(documents, true);
    }

    /// Builds the lexical postings without retaining another copy of document
    /// bodies. Use this when the caller owns an authoritative on-disk source
    /// and resolves result content separately.
    pub fn add_documents_compact(&mut self, documents: Vec<Bm25Document>) {
        self.add_documents_with_content(documents, false);
    }

    fn add_documents_with_content(&mut self, documents: Vec<Bm25Document>, retain_content: bool) {
        self.clear();
        for document in documents {
            self.add_document_internal(document, retain_content);
        }
    }

    /// Adds one document and immediately releases its source text after tokenization.
    /// This keeps peak memory bounded while a large JSONL corpus is scanned.
    pub fn add_document_compact(&mut self, document: Bm25Document) {
        self.add_document_internal(document, false);
    }

    fn clear(&mut self) {
        self.documents.clear();
        self.document_frequencies.clear();
        self.inverted_index.clear();
        self.average_document_length = 0.0;
        self.total_document_length = 0;
    }

    fn add_document_internal(&mut self, document: Bm25Document, retain_content: bool) {
        let tokens = tokenize(&document.content);
        if tokens.is_empty() {
            return;
        }

        let mut term_frequencies = HashMap::new();
        for token in &tokens {
            *term_frequencies.entry(token.clone()).or_insert(0) += 1;
        }

        let document_length = tokens.len();
        self.total_document_length += document_length;
        let document_index = self.documents.len();

        for (term, frequency) in &term_frequencies {
            *self.document_frequencies.entry(term.clone()).or_insert(0) += 1;
            self.inverted_index.entry(term.clone()).or_default().push(Posting {
                document_index,
                term_frequency: *frequency,
            });
        }

        let normalized_content = if retain_content {
            Some(normalize_phrase(&document.content))
        } else {
            None
        };
        self.documents.push(IndexedDocument {
            document_id: document.id,
            content: retain_content.then_some(document.content),
            document_length,
            normalized_content,
        });
        self.average_document_length =
            self.total_document_length as f64 / self.documents.len() as f64;
    }

    pub fn document_count(&self) -> usize {
        self.documents.len()
    }

    pub fn average_document_length(&self) -> f64 {
        self.average_document_length
    }

    pub fn document_frequency(&self, term: &str) -> usize {
        self.document_frequencies
            .get(&term.to_lowercase())
            .copied()
            .unwrap_or(0)
    }

    fn calculate_idf(&self, term: &str) -> f64 {
        let total = self.documents.len() as f64;

        if total <= 0.0 {
            return 0.0;
        }

        let frequency = self.document_frequency(term) as f64;

        // BM25+ style positive IDF.
        (1.0 + (total - frequency + 0.5) / (frequency + 0.5)).ln()
    }

    pub fn search(&self, query: &str, top_k: usize) -> Vec<SearchResult> {
        if self.documents.is_empty() || top_k == 0 || query.trim().is_empty() {
            return Vec::new();
        }

        let query_tokens = tokenize(query);

        let mut query_terms: HashMap<String, usize> = HashMap::new();

        for token in query_tokens {
            if is_query_stopword(&token) {
                continue;
            }

            *query_terms.entry(token).or_insert(0) += 1;
        }

        if query_terms.is_empty() {
            return Vec::new();
        }

        let query_term_count = query_terms.len() as f64;
        let normalized_query = normalize_phrase(query);

        let explicit_identifiers: HashSet<String> = query_terms
            .keys()
            .filter(|term| is_explicit_identifier(term))
            .cloned()
            .collect();

        let mut candidate_indices = HashSet::new();

        for term in query_terms.keys() {
            if let Some(postings) = self.inverted_index.get(term) {
                for posting in postings {
                    candidate_indices.insert(posting.document_index);
                }
            }
        }

        let mut candidate_indices: Vec<usize> = candidate_indices.into_iter().collect();

        candidate_indices.sort_unstable();

        let mut results = Vec::new();

        for document_index in candidate_indices {
            let indexed = &self.documents[document_index];
            let mut score = 0.0;
            let mut matched_terms = 0usize;
            let mut matched_identifiers = 0usize;

            for (term, query_frequency) in &query_terms {
                let tf = self
                    .inverted_index
                    .get(term)
                    .and_then(|postings| {
                        postings
                            .binary_search_by_key(&document_index, |posting| posting.document_index)
                            .ok()
                            .map(|position| postings[position].term_frequency)
                    })
                    .unwrap_or(0);

                if tf == 0 {
                    continue;
                }

                matched_terms += 1;

                if explicit_identifiers.contains(term) {
                    matched_identifiers += 1;
                }

                let idf = self.calculate_idf(term);
                let tf = tf as f64;
                let doc_len = indexed.document_length as f64;

                let length_ratio = if self.average_document_length > 0.0 {
                    doc_len / self.average_document_length
                } else {
                    0.0
                };

                let denominator = tf + self.k1 * (1.0 - self.b + self.b * length_ratio);

                let bm25 = if denominator > 0.0 {
                    idf * (tf * (self.k1 + 1.0)) / denominator
                } else {
                    0.0
                };

                // Query repetition has a small effect, not unlimited influence.
                let query_weight = 1.0 + ((*query_frequency as f64 - 1.0).min(2.0) * 0.15);

                score += bm25 * query_weight;

                // Rare terms are useful signals, but never hard filters.
                let document_frequency = self.document_frequency(term);

                if document_frequency > 0
                    && document_frequency <= (self.documents.len() / 100).max(2)
                {
                    score += idf * RARE_TERM_WEIGHT;
                }
            }

            if matched_terms == 0 {
                continue;
            }

            // Reward broad query coverage.
            let coverage = matched_terms as f64 / query_term_count;
            score += coverage * COVERAGE_WEIGHT;

            // Reward explicit technical identifier matches.
            if !explicit_identifiers.is_empty() {
                let identifier_coverage =
                    matched_identifiers as f64 / explicit_identifiers.len() as f64;

                score += identifier_coverage * IDENTIFIER_WEIGHT;
            }

            // Reward exact contiguous phrase matches.
            if normalized_query.len() >= 3
                && indexed.normalized_content.as_ref()
                    .is_some_and(|content| content.contains(&normalized_query))
            {
                score += EXACT_PHRASE_WEIGHT;
            }

            // Reject documents with no actual lexical relevance.
            if score > MIN_SCORE && score.is_finite() {
                results.push(SearchResult {
                    document_id: indexed.document_id.clone(),
                    content: indexed.content.clone().unwrap_or_default(),
                    score,
                });
            }
        }

        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        results.truncate(top_k);
        results
    }
}

impl Default for Bm25Index {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================
// Tokenization
// ============================================================

pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii_buffer = String::new();
    let mut unicode_buffer = String::new();

    let flush_ascii = |buffer: &mut String, output: &mut Vec<String>| {
        if buffer.is_empty() {
            return;
        }

        let original = buffer.clone();
        let token = original.to_lowercase();

        if token.len() >= 2 {
            output.push(token.clone());

            for part in split_identifier(&original) {
                let normalized = part.to_lowercase();

                if normalized.len() >= 2 && normalized != token {
                    output.push(normalized);
                }
            }
        }

        buffer.clear();
    };

    let flush_unicode = |buffer: &mut String, output: &mut Vec<String>| {
        if buffer.is_empty() {
            return;
        }

        let word = buffer.to_lowercase();

        if word.chars().count() >= 2 {
            output.push(word.clone());

            let chars: Vec<char> = word.chars().collect();

            // Hangul syllable bigrams improve Korean partial matching.
            if chars.iter().any(|c| is_hangul(*c)) && chars.len() >= 2 {
                for pair in chars.windows(2) {
                    output.push(pair.iter().collect::<String>());
                }
            }
        }

        buffer.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            flush_unicode(&mut unicode_buffer, &mut tokens);
            ascii_buffer.push(ch);
        } else if is_hangul(ch) || is_cjk(ch) {
            flush_ascii(&mut ascii_buffer, &mut tokens);
            unicode_buffer.push(ch);
        } else {
            flush_ascii(&mut ascii_buffer, &mut tokens);
            flush_unicode(&mut unicode_buffer, &mut tokens);
        }
    }

    flush_ascii(&mut ascii_buffer, &mut tokens);
    flush_unicode(&mut unicode_buffer, &mut tokens);

    // Preserve language spellings that cannot be represented by
    // ordinary ASCII identifier splitting.
    let lower = text.to_lowercase();

    for special in ["c++", "c#", "f#"] {
        if lower.contains(special) && !tokens.iter().any(|t| t == special) {
            tokens.push(special.to_string());
        }
    }

    tokens
}

fn split_identifier(token: &str) -> Vec<String> {
    let chars: Vec<char> = token.chars().collect();
    let mut parts = Vec::new();
    let mut current = String::new();

    for (index, ch) in chars.iter().copied().enumerate() {
        if ch == '_' {
            push_identifier_part(&mut current, &mut parts);
            continue;
        }

        let previous = current.chars().last();

        let next = chars.get(index + 1).copied();

        let camel_boundary = match (previous, Some(ch)) {
            (Some(prev), Some(curr)) => {
                (prev.is_ascii_lowercase() && curr.is_ascii_uppercase())
                    || (prev.is_ascii_digit() != curr.is_ascii_digit())
                    || (prev.is_ascii_uppercase()
                        && curr.is_ascii_uppercase()
                        && next.is_some_and(|n| n.is_ascii_lowercase()))
            }
            _ => false,
        };

        if camel_boundary {
            push_identifier_part(&mut current, &mut parts);
        }

        current.push(ch);
    }

    push_identifier_part(&mut current, &mut parts);

    parts
}

fn push_identifier_part(current: &mut String, output: &mut Vec<String>) {
    if current.len() >= 2 {
        output.push(current.clone());
    }

    current.clear();
}
fn is_hangul(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
    )
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
    )
}

pub fn is_explicit_identifier(term: &str) -> bool {
    if term.len() < 3 {
        return false;
    }

    let has_digit = term.chars().any(|c| c.is_ascii_digit());
    let has_separator = term.contains('_') || term.contains('.');
    let all_upper = term
        .chars()
        .all(|c| !c.is_ascii_alphabetic() || c.is_ascii_uppercase());

    has_digit || has_separator || all_upper
}

pub fn is_query_stopword(term: &str) -> bool {
    const STOPWORDS: &[&str] = &[
        "a",
        "an",
        "and",
        "are",
        "as",
        "at",
        "be",
        "been",
        "being",
        "but",
        "by",
        "can",
        "could",
        "did",
        "do",
        "does",
        "for",
        "from",
        "had",
        "has",
        "have",
        "how",
        "i",
        "if",
        "in",
        "into",
        "is",
        "it",
        "its",
        "may",
        "might",
        "of",
        "on",
        "or",
        "our",
        "should",
        "so",
        "than",
        "that",
        "the",
        "their",
        "them",
        "then",
        "there",
        "these",
        "this",
        "those",
        "to",
        "was",
        "we",
        "were",
        "what",
        "when",
        "where",
        "which",
        "who",
        "why",
        "will",
        "with",
        "would",
        "you",
        "your",
        "그리고",
        "그런데",
        "그러면",
        "그래서",
        "하지만",
        "대한",
        "대해서",
        "무엇",
        "무엇을",
        "어떻게",
        "어떤",
        "이것",
        "저것",
        "그것",
        "하는",
        "하다",
        "있다",
        "없다",
        "에서",
        "으로",
        "에게",
        "부터",
        "까지",
        "입니다",
        "인가",
        "인가요",
        "해줘",
        "알려줘",
        "설명해",
        "설명",
        "해주세요",
    ];

    STOPWORDS.contains(&term)
}

pub fn normalize_phrase(text: &str) -> String {
    let mut output = String::new();
    let mut previous_space = true;

    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || is_hangul(ch) || is_cjk(ch) {
            output.push(ch);
            previous_space = false;
        } else if !previous_space {
            output.push(' ');
            previous_space = true;
        }
    }

    output.trim().to_string()
}

// ============================================================
// Tests
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn documents() -> Vec<Bm25Document> {
        vec![
            Bm25Document {
                id: "rust".into(),
                content: "Rust ownership borrowing lifetime memory safety".into(),
            },
            Bm25Document {
                id: "windows".into(),
                content: "Windows kernel syscall user mode kernel mode transition".into(),
            },
            Bm25Document {
                id: "generic".into(),
                content: "Windows operating system general API overview".into(),
            },
            Bm25Document {
                id: "korean".into(),
                content: "윈도우 커널 모드와 유저 모드 사이의 시스템 콜 전환".into(),
            },
            Bm25Document {
                id: "identifier".into(),
                content: "NtQuerySystemInformation retrieves system information from Windows"
                    .into(),
            },
        ]
    }

    #[test]
    fn empty_index_returns_no_results() {
        let index = Bm25Index::new();
        assert!(index.search("Windows kernel", 5).is_empty());
    }

    #[test]
    fn empty_query_returns_no_results() {
        let mut index = Bm25Index::new();
        index.add_documents(documents());
        assert!(index.search("", 5).is_empty());
    }

    #[test]
    fn top_k_is_respected() {
        let mut index = Bm25Index::new();
        index.add_documents(documents());

        assert_eq!(index.search("Windows kernel", 1).len(), 1);
    }

    #[test]
    fn results_are_sorted_by_score() {
        let mut index = Bm25Index::new();
        index.add_documents(documents());

        let results = index.search("Windows kernel syscall", 10);

        assert!(results.len() >= 1);

        for pair in results.windows(2) {
            assert!(pair[0].score >= pair[1].score);
        }
    }

    #[test]
    fn korean_tokens_are_generated() {
        let tokens = tokenize("윈도우 커널 모드");

        assert!(tokens.contains(&"윈도우".to_string()));
        assert!(tokens.contains(&"커널".to_string()));
        assert!(tokens.contains(&"모드".to_string()));
    }

    #[test]
    fn korean_partial_matching_uses_bigrams() {
        let tokens = tokenize("시스템콜");

        assert!(tokens.contains(&"시스템콜".to_string()));
        assert!(tokens.contains(&"시스".to_string()));
        assert!(tokens.contains(&"스템".to_string()));
    }

    #[test]
    fn snake_case_is_split() {
        let tokens = tokenize("document_frequency");

        assert!(tokens.contains(&"document_frequency".to_string()));
        assert!(tokens.contains(&"document".to_string()));
        assert!(tokens.contains(&"frequency".to_string()));
    }

    #[test]
    fn camel_case_is_split() {
        let tokens = tokenize("NtQuerySystemInformation");

        assert!(tokens.contains(&"nt".to_string()));
        assert!(tokens.contains(&"query".to_string()));
        assert!(tokens.contains(&"system".to_string()));
        assert!(tokens.contains(&"information".to_string()));
    }

    #[test]
    fn technical_identifier_is_retrievable() {
        let mut index = Bm25Index::new();
        index.add_documents(documents());

        let results = index.search("NtQuerySystemInformation", 5);

        assert!(!results.is_empty());
        assert_eq!(results[0].document_id, "identifier");
    }

    #[test]
    fn korean_query_retrieves_korean_document() {
        let mut index = Bm25Index::new();
        index.add_documents(documents());

        let results = index.search("윈도우 커널 모드", 5);

        assert!(!results.is_empty());
        assert_eq!(results[0].document_id, "korean");
    }

    #[test]
    fn rare_terms_do_not_hard_filter_other_documents() {
        let input = vec![
            Bm25Document {
                id: "a".into(),
                content: "Windows SYSCALL kernel transition".into(),
            },
            Bm25Document {
                id: "b".into(),
                content: "Windows kernel architecture and system internals".into(),
            },
        ];

        let mut index = Bm25Index::new();
        index.add_documents(input);

        let results = index.search("Windows SYSCALL kernel", 10);

        assert!(results.iter().any(|r| r.document_id == "a"));
        assert!(results.iter().any(|r| r.document_id == "b"));
    }

    #[test]
    fn document_frequency_is_calculated() {
        let mut index = Bm25Index::new();
        index.add_documents(documents());

        assert!(index.document_frequency("windows") >= 2);
        assert_eq!(index.document_frequency("not_existing"), 0);
    }

    #[test]
    fn average_document_length_is_positive() {
        let mut index = Bm25Index::new();
        index.add_documents(documents());

        assert!(index.average_document_length() > 0.0);
    }

    #[test]
    fn stopwords_are_removed_from_query() {
        let mut index = Bm25Index::new();
        index.add_documents(documents());

        let results = index.search("the Windows kernel", 5);

        assert!(!results.is_empty());
    }
    #[test]
    fn camel_case_preserves_original_identifier() {
        let tokens = tokenize("NtQuerySystemInformation");

        assert!(tokens.contains(&"ntquerysysteminformation".to_string()));
    }

    #[test]
    fn snake_case_parts_are_not_duplicated() {
        let tokens = tokenize("document_frequency");

        assert_eq!(tokens.iter().filter(|t| *t == "document").count(), 1);

        assert_eq!(tokens.iter().filter(|t| *t == "frequency").count(), 1);
    }

    #[test]
    fn win32_token_is_not_duplicated() {
        let tokens = tokenize("Win32");

        assert_eq!(tokens.iter().filter(|t| *t == "win32").count(), 1);
    }

    #[test]
    fn arm64_token_is_not_duplicated() {
        let tokens = tokenize("ARM64");

        assert_eq!(tokens.iter().filter(|t| *t == "arm64").count(), 1);
    }

    #[test]
    fn repeated_words_preserve_term_frequency() {
        let tokens = tokenize("document document");

        assert_eq!(tokens.iter().filter(|t| *t == "document").count(), 2);
    }
}
