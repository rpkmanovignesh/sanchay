//! Template filters shared by the Askama views.

/// Renders the first letter or digit of a name for monogram badges.
///
/// Askama's built-in `truncate(1)` appends an ellipsis when the value is
/// longer than one character, which turned every avatar into "M…". This
/// filter keeps the badge to a single initial instead.
pub fn initial<T: std::fmt::Display>(value: T) -> askama::Result<String> {
    let text = value.to_string();
    Ok(text
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::initial;

    #[test]
    fn takes_one_letter_without_ellipsis() {
        assert_eq!(initial("Malt & Moss").unwrap(), "M");
        assert_eq!(initial("greenleaf grocers").unwrap(), "G");
        assert_eq!(initial("  ").unwrap(), "");
    }
}
