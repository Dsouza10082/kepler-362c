use super::*;

/// The words of an answer without code, tables' rules, addresses and Markdown signs.
pub(super) fn speakable(text: &str) -> String {
    let mut out = String::new();
    let mut code = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("```") {
            // One line can hold both ends of the code.
            code ^= !rest.contains("```");
            continue;
        }
        if code || !line.contains(char::is_alphanumeric) {
            continue;
        }
        let marks = ['#', '>', '•', '|', ' '];
        let mut line = line.trim_start_matches(marks);
        // The mark of a list has a space after it. In "-7" and "**-7**" it is a sign.
        while let Some(rest) = line.strip_prefix("- ").or(line.strip_prefix("* ")) {
            line = rest.trim_start_matches(marks);
        }
        // Between two spaces it multiplies.
        let line = line.replace(" * ", " × ");
        let mut chars = line.chars().peekable();
        let mut plain = String::new();
        while let Some(c) = chars.next() {
            match c {
                '*' | '`' | '[' => {}
                '|' => plain.push(','),
                // A link is read as its text.
                ']' if chars.peek() == Some(&'(') => {
                    chars.by_ref().find(|c| *c == ')');
                }
                ']' => {}
                c => plain.push(c),
            }
        }
        let words = plain.split_whitespace().filter(|w| !w.contains("://"));
        let words = words.collect::<Vec<_>>().join(" ").replace(" ,", ",");
        let words = words.trim_end_matches([',', ' ']);
        if words.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(words);
        // A pause between the items of a list.
        if !words.ends_with(['.', '!', '?', ':', ';']) {
            out.push('.');
        }
    }
    out
}

/// A text in pieces that end with a sentence, or with a word when a sentence is very long.
pub(super) fn pieces(text: &str) -> Vec<String> {
    let mut pieces = vec![String::new()];
    let mut sentence = String::new();
    let mut words = text.split_whitespace().peekable();
    while let Some(word) = words.next() {
        if !sentence.is_empty() {
            sentence.push(' ');
        }
        // A word this long is no word, and the service refuses it.
        sentence.extend(word.chars().take(PIECE));
        let ends = word.ends_with(['.', '!', '?', ':', ';']);
        if !ends && sentence.chars().count() < PIECE && words.peek().is_some() {
            continue;
        }
        let last = pieces.last_mut().unwrap();
        if last.is_empty() {
            *last = std::mem::take(&mut sentence);
        } else if last.chars().count() + sentence.chars().count() < PIECE {
            last.push(' ');
            last.push_str(&std::mem::take(&mut sentence));
        } else {
            pieces.push(std::mem::take(&mut sentence));
        }
    }
    pieces.retain(|piece| !piece.is_empty());
    pieces
}
