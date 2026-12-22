//! Expands KiCad bus names such as `D[0..7]`, `{SDA SCL}` and `USB{USB}` into
//! their member nets.

use std::collections::HashMap;

/// One member of a bus: `key` matches members across sheets, `name` is the
/// member's net name in the sheet that wrote the bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub key: String,
    pub name: String,
}

/// True when `text` uses bus syntax.
pub fn is_bus(text: &str) -> bool {
    parse_vector(text).is_some() || (text.ends_with('}') && group_start(text).is_some())
}

/// Where a group's `{` is. In `~{RST}`, `_{X}` and `^{X}` the brace is text formatting.
fn group_start(text: &str) -> Option<usize> {
    let b = text.as_bytes();
    (0..b.len()).find(|&i| b[i] == b'{' && !(i > 0 && matches!(b[i - 1], b'~' | b'_' | b'^')))
}

/// `PREFIX[a..b]` into (PREFIX, a, b).
fn parse_vector(text: &str) -> Option<(&str, i64, i64)> {
    let open = text.find('[')?;
    let body = text.strip_suffix(']')?.get(open + 1..)?;
    let (a, b) = body.split_once("..")?;
    Some((
        &text[..open],
        a.trim().parse().ok()?,
        b.trim().parse().ok()?,
    ))
}

fn range(a: i64, b: i64) -> Vec<i64> {
    if a <= b {
        (a..=b).collect()
    } else {
        (b..=a).rev().collect()
    }
}

/// Expands a bus name. Vectors match across sheets by index, groups by member name.
pub fn members(text: &str, aliases: &HashMap<String, Vec<String>>) -> Vec<Member> {
    if let Some((prefix, a, b)) = parse_vector(text) {
        return range(a, b)
            .into_iter()
            .map(|i| Member {
                key: format!("#{i}"),
                name: format!("{prefix}{i}"),
            })
            .collect();
    }
    let (Some(open), true) = (group_start(text), text.ends_with('}')) else {
        return Vec::new();
    };
    let prefix = &text[..open];
    let inner = &text[open + 1..text.len() - 1];
    let mut bases: Vec<String> = Vec::new();
    for part in inner.split([' ', ',']).filter(|p| !p.is_empty()) {
        if let Some(alias) = aliases.get(part) {
            for m in alias {
                expand_base(m, &mut bases);
            }
        } else {
            expand_base(part, &mut bases);
        }
    }
    bases
        .into_iter()
        .map(|base| Member {
            name: if prefix.is_empty() {
                base.clone()
            } else {
                format!("{prefix}.{base}")
            },
            key: base,
        })
        .collect()
}

fn expand_base(part: &str, out: &mut Vec<String>) {
    match parse_vector(part) {
        Some((p, a, b)) => out.extend(range(a, b).into_iter().map(|i| format!("{p}{i}"))),
        None => out.push(part.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_key_by_index() {
        let m = members("DQ[0..2]", &HashMap::new());
        assert_eq!(
            m.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["DQ0", "DQ1", "DQ2"]
        );
        assert_eq!(m[2].key, "#2");
        assert_eq!(members("A[3..1]", &HashMap::new())[0].name, "A3");
    }

    #[test]
    fn groups_and_aliases() {
        let aliases = HashMap::from([(
            "USB".to_string(),
            vec!["D_P".to_string(), "D_N".to_string()],
        )]);
        let m = members("J1{USB}", &aliases);
        assert_eq!(
            m[0],
            Member {
                key: "D_P".into(),
                name: "J1.D_P".into()
            }
        );
        assert_eq!(members("UART{TX, RX}", &HashMap::new())[0].name, "UART.TX");
        let m = members("{SDA SCL D[0..1]}", &aliases);
        assert_eq!(
            m.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["SDA", "SCL", "D0", "D1"]
        );
        assert!(!is_bus("I2C_~{RST}") && !is_bus("~{CS}") && is_bus("~{X}{A ~{B}}"));
        assert_eq!(members("{A ~{B}}", &HashMap::new())[1].name, "~{B}");
        assert!(is_bus("{A B}") && is_bus("X[0..3]") && !is_bus("PLAIN") && !is_bus("A[0]"));
    }
}
