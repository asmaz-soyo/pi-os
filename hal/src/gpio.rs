//! GPIO の割り込みのきっかけ。

/// どのエッジで割り込むか
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// Low から High へ(ボタンを押した瞬間など)
    Rising,
    /// High から Low へ(離した瞬間、プルアップのボタンを押した瞬間)
    Falling,
    /// 両方
    Both,
}

impl Edge {
    /// `rising` / `falling` / `both`(Linux の sysfs の `edge` と同じ名前。末尾の改行は無視)
    pub fn parse(text: &[u8]) -> Option<Self> {
        match text.strip_suffix(b"\n").unwrap_or(text) {
            b"rising" => Some(Self::Rising),
            b"falling" => Some(Self::Falling),
            b"both" => Some(Self::Both),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_are_named_like_linux_sysfs() {
        assert_eq!(Edge::parse(b"rising"), Some(Edge::Rising));
        assert_eq!(Edge::parse(b"falling\n"), Some(Edge::Falling));
        assert_eq!(Edge::parse(b"both"), Some(Edge::Both));
        assert_eq!(Edge::parse(b"none"), None);
        assert_eq!(Edge::parse(b"Falling"), None);
    }
}
