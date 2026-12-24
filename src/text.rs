//! Chat components as SVC builds them (Component.translatable/literal with styles), kept as a
//! small tree the Horizon glue turns into `mod_api::Text`.

#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Literal(String),
    Translate { key: String, fallback: Option<String>, args: Vec<Component> },
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Style {
    pub color: Option<&'static str>,
    pub bold: bool,
    pub run_command: Option<String>,
    pub hover: Option<Box<Component>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Component {
    pub content: Content,
    pub style: Style,
}

impl Component {
    pub fn literal(s: &str) -> Self {
        Self { content: Content::Literal(s.to_owned()), style: Style::default() }
    }
    pub fn translatable(key: &str, args: &[Component]) -> Self {
        Self { content: Content::Translate { key: key.to_owned(), fallback: None, args: args.to_vec() }, style: Style::default() }
    }
    pub fn translatable_fallback(key: &str, fallback: &str, args: &[Component]) -> Self {
        Self { content: Content::Translate { key: key.to_owned(), fallback: Some(fallback.to_owned()), args: args.to_vec() }, style: Style::default() }
    }
    pub fn color(mut self, color: &'static str) -> Self {
        self.style.color = Some(color);
        self
    }
    pub fn bold(mut self) -> Self {
        self.style.bold = true;
        self
    }
    pub fn run_command(mut self, command: &str) -> Self {
        self.style.run_command = Some(command.to_owned());
        self
    }
    pub fn hover(mut self, text: Component) -> Self {
        self.style.hover = Some(Box::new(text));
        self
    }
    /// ComponentUtils.wrapInSquareBrackets.
    pub fn square_brackets(self) -> Self {
        Self::translatable("chat.square_brackets", &[self])
    }
    /// The translation key, for tests and logs.
    pub fn key(&self) -> &str {
        match &self.content {
            Content::Translate { key, .. } => key,
            Content::Literal(s) => s,
        }
    }
}

/// Brigadier StringArgumentType.escapeIfRequired.
pub fn escape_if_required(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+')) {
        return s.to_owned();
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        if c == '\\' || c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out + "\""
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_styled_components() {
        let t = Component::literal("x").color("green").square_brackets();
        assert_eq!(t.key(), "chat.square_brackets");
        assert_eq!(escape_if_required("pw"), "pw");
        assert_eq!(escape_if_required("my \"pw\""), r#""my \"pw\"""#);
    }
}
