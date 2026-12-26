//! File name patterns such as `*.jpg;*.png`.

/// A list of wildcard patterns matched against a file name, ignoring case.
///
/// `*` stands for any run of characters and `?` for exactly one. Patterns are separated by `;`
/// or `,`. An empty list matches every name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NamePattern {
    patterns: Vec<Vec<char>>,
}

impl NamePattern {
    pub fn parse(text: &str) -> Self {
        let patterns = text
            .split([';', ','])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(|part| part.to_lowercase().chars().collect())
            .collect();
        Self { patterns }
    }

    pub fn matches(&self, name: &str) -> bool {
        if self.patterns.is_empty() {
            return true;
        }
        let name: Vec<char> = name.to_lowercase().chars().collect();
        self.patterns.iter().any(|pattern| wildcard(pattern, &name))
    }
}

/// Iterative wildcard match with backtracking to the last `*`.
fn wildcard(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_pattern_matches_everything() {
        assert!(NamePattern::parse("").matches("anything.bin"));
        assert!(NamePattern::parse(" ; ").matches(""));
    }

    #[test]
    fn matches_any_listed_pattern_ignoring_case() {
        let pattern = NamePattern::parse("*.jpg; *.PNG,report-??.pdf");
        assert!(pattern.matches("photo.JPG"));
        assert!(pattern.matches("a.png"));
        assert!(pattern.matches("report-07.pdf"));
        assert!(!pattern.matches("report-7.pdf"));
        assert!(!pattern.matches("photo.jpg.part"));
        assert!(!pattern.matches("notes.txt"));
    }

    #[test]
    fn star_backtracks() {
        let pattern = NamePattern::parse("a*b*c");
        assert!(pattern.matches("abc"));
        assert!(pattern.matches("a-b-b-c"));
        assert!(!pattern.matches("a-b-b"));
        assert!(NamePattern::parse("*").matches("x"));
        assert!(NamePattern::parse("img_*").matches("IMG_0001.heic"));
    }
}
