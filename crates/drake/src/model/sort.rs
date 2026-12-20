use std::cmp::Ordering;
use std::fmt::Write as _;
use std::iter::Peekable;

/// Digit runs compare by significant length then lexically, avoiding integer parsing and overflow.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a = a.to_lowercase();
    let b = b.to_lowercase();
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let ra = take_digits(&mut ai);
                    let rb = take_digits(&mut bi);
                    let ord = cmp_digit_runs(&ra, &rb);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    match ca.cmp(&cb) {
                        Ordering::Equal => {
                            ai.next();
                            bi.next();
                        }
                        ord => return ord,
                    }
                }
            }
        }
    }
}

/// A significant-digit length prefix makes digit runs sortable by plain byte order.
pub fn natural_key(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut key = String::with_capacity(lower.len() + 8);
    let mut it = lower.chars().peekable();
    while let Some(&c) = it.peek() {
        if c.is_ascii_digit() {
            let run = take_digits(&mut it);
            let digits = run.trim_start_matches('0');
            // Writing to a String cannot fail.
            let _ = write!(key, "{:03}", digits.len().min(999));
            key.push_str(digits);
        } else {
            key.push(c);
            it.next();
        }
    }
    key
}

fn take_digits(it: &mut Peekable<impl Iterator<Item = char>>) -> String {
    let mut s = String::new();
    while let Some(&c) = it.peek() {
        if c.is_ascii_digit() {
            s.push(c);
            it.next();
        } else {
            break;
        }
    }
    s
}

/// Compare two all-digit strings as numbers, ignoring leading zeros and without
/// parsing (so arbitrarily long runs are safe).
fn cmp_digit_runs(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::natural_cmp;
    use std::cmp::Ordering;

    fn sorted(mut v: Vec<&str>) -> Vec<&str> {
        v.sort_by(|a, b| natural_cmp(a, b));
        v
    }

    #[test]
    fn numeric_runs_sort_by_value() {
        assert_eq!(
            sorted(vec!["storm_10", "storm_1", "storm_100", "storm_2"]),
            vec!["storm_1", "storm_2", "storm_10", "storm_100"]
        );
    }

    #[test]
    fn pure_numbers_and_text() {
        assert_eq!(sorted(vec!["10", "2", "1"]), vec!["1", "2", "10"]);
        assert_eq!(sorted(vec!["banana", "apple"]), vec!["apple", "banana"]);
    }

    #[test]
    fn case_insensitive() {
        assert_eq!(natural_cmp("Apple", "apple"), Ordering::Equal);
        assert_eq!(natural_cmp("FILE2", "file10"), Ordering::Less);
    }

    #[test]
    fn leading_zeros_are_ignored() {
        assert_eq!(natural_cmp("file007", "file7"), Ordering::Equal);
        assert_eq!(natural_cmp("v09", "v10"), Ordering::Less);
    }

    #[test]
    fn multiple_numeric_segments() {
        assert_eq!(natural_cmp("a10b2", "a10b10"), Ordering::Less);
        assert_eq!(natural_cmp("a2b9", "a10b1"), Ordering::Less);
    }

    #[test]
    fn natural_key_orders_like_natural_cmp() {
        let names = [
            "storm_10",
            "storm_1",
            "storm_100",
            "storm_2",
            "10",
            "2",
            "1",
            "banana",
            "Apple",
            "FILE2",
            "file10",
            "file007",
            "v09",
            "v10",
            "a10b2",
            "a10b10",
            "a2b9",
            "a10b1",
            "file1",
            "filea",
            "file.txt",
            "file-2",
            "file 3",
            "",
            "0",
            "000",
            "ä",
            "z",
        ];
        for a in names {
            for b in names {
                assert_eq!(
                    super::natural_key(a).cmp(&super::natural_key(b)),
                    natural_cmp(a, b),
                    "{a:?} vs {b:?}"
                );
            }
        }
    }

    #[test]
    fn digits_before_letters_at_a_shared_prefix() {
        // "file1" vs "filea": digit run vs letter → '1' < 'a'.
        assert_eq!(natural_cmp("file1", "filea"), Ordering::Less);
    }
}
