//! Deterministic matching helpers shared by connectors.
//!
//! Everything here is pure and unit-tested; connectors combine these into a
//! 0..1 score. The LLM phase (docs/CONNECTORS.md) may *add* candidates, never
//! override these scores.

/// ASCII soundex (same algorithm as the storage search index uses, so
/// connector scores are comparable with the built-in search).
pub fn soundex(token: &str) -> Option<String> {
    let letters: Vec<char> = token
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_uppercase()
        .chars()
        .collect();
    if letters.is_empty() {
        return None;
    }
    let codes: std::collections::HashMap<char, char> = [
        ('B', '1'),
        ('F', '1'),
        ('P', '1'),
        ('V', '1'),
        ('C', '2'),
        ('G', '2'),
        ('J', '2'),
        ('K', '2'),
        ('Q', '2'),
        ('S', '2'),
        ('X', '2'),
        ('Z', '2'),
        ('D', '3'),
        ('T', '3'),
        ('L', '4'),
        ('M', '5'),
        ('N', '5'),
        ('R', '6'),
    ]
    .into_iter()
    .collect();

    let first = letters[0];
    let mut out = String::new();
    out.push(first);
    let mut prev = codes.get(&first).copied();
    for &c in &letters[1..] {
        let code = codes.get(&c).copied();
        if let Some(code) = code {
            if Some(code) != prev {
                out.push(code);
            }
        }
        if c != 'H' && c != 'W' {
            prev = code;
        }
    }
    out.truncate(4);
    while out.len() < 4 {
        out.push('0');
    }
    Some(out)
}

/// Lowercased, punctuation-stripped tokens of a name.
pub fn name_tokens(name: &str) -> Vec<String> {
    name.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '-'))
        .filter(|t| !t.is_empty())
        .map(|t| t.to_lowercase())
        .collect()
}

/// 0..1 name similarity: token overlap + soundex agreement on the surname.
pub fn name_score(query_tokens: &[String], candidate_tokens: &[String]) -> f64 {
    if query_tokens.is_empty() || candidate_tokens.is_empty() {
        return 0.0;
    }
    let q: std::collections::HashSet<_> = query_tokens.iter().cloned().collect();
    let c: std::collections::HashSet<_> = candidate_tokens.iter().cloned().collect();
    let overlap = q.intersection(&c).count() as f64;
    let token_score = overlap / q.len().max(c.len()) as f64;

    let q_surname = query_tokens.last();
    let c_surname = candidate_tokens.last();
    let soundex_score = match (
        q_surname.and_then(|s| soundex(s)),
        c_surname.and_then(|s| soundex(s)),
    ) {
        (Some(a), Some(b)) if a == b => 1.0,
        (Some(_), Some(_)) => 0.4,
        _ => 0.5,
    };

    (0.6 * token_score + 0.4 * soundex_score).min(1.0)
}

/// 0..1 score for a year against an optional query year: exact = 1.0,
/// linear decay to 0 at ±10 years.
pub fn year_score(query_year: Option<i32>, candidate_year: Option<i32>) -> f64 {
    match (query_year, candidate_year) {
        (Some(q), Some(c)) => {
            let d = (q - c).abs();
            if d == 0 {
                1.0
            } else if d >= 10 {
                0.0
            } else {
                1.0 - d as f64 / 10.0
            }
        }
        (None, _) | (_, None) => 0.5, // unknown on either side: neutral
    }
}

/// Combine sub-scores with weights (weights should sum to ~1).
pub fn combine(parts: &[(f64, f64)]) -> f64 {
    let total_w: f64 = parts.iter().map(|(w, _)| w).sum();
    if total_w <= 0.0 {
        return 0.0;
    }
    (parts.iter().map(|(w, s)| w * s).sum::<f64>() / total_w).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soundex_matches_storage_algorithm_examples() {
        assert_eq!(soundex("Kennedy"), Some("K530".to_string()));
        assert_eq!(soundex("Robert"), Some("R163".to_string()));
        assert_eq!(soundex("Lee"), Some("L000".to_string()));
        assert_eq!(soundex(""), None);
    }

    #[test]
    fn name_score_exact_and_phonetic() {
        let q = name_tokens("John Fitzgerald Kennedy");
        assert!(name_score(&q, &name_tokens("John Fitzgerald Kennedy")) > 0.99);
        // same surname, different given name still scores well via soundex
        let s = name_score(&name_tokens("Kennedy"), &name_tokens("Kennedy"));
        assert!(s > 0.99);
        let partial = name_score(&name_tokens("John Kennedy"), &name_tokens("Mary Kennedy"));
        assert!(partial > 0.4 && partial < 0.95);
        assert_eq!(name_score(&[], &name_tokens("x")), 0.0);
    }

    #[test]
    fn year_score_decay() {
        assert_eq!(year_score(Some(1900), Some(1900)), 1.0);
        assert_eq!(year_score(Some(1900), Some(1905)), 0.5);
        assert_eq!(year_score(Some(1900), Some(1910)), 0.0);
        assert_eq!(year_score(None, Some(1900)), 0.5);
    }

    #[test]
    fn combine_normalizes_weights() {
        assert!((combine(&[(0.5, 1.0), (0.5, 0.0)]) - 0.5).abs() < 1e-9);
        assert_eq!(combine(&[]), 0.0);
    }
}
