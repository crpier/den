//! Theme colors are presentation data, independent of a specific frontend.
use crate::syntax::Role;
use serde::{Deserialize, Deserializer, de};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeColor {
    Terminal,
    Rgb(u8, u8, u8),
}

impl<'de> Deserialize<'de> for ThemeColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value == "terminal" {
            return Ok(Self::Terminal);
        }
        if let Some(hex) = value.strip_prefix('#')
            && hex.len() == 6
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && let Ok(value) = u32::from_str_radix(hex, 16)
        {
            return Ok(rgb(value));
        }
        Err(de::Error::custom("expected #RRGGBB or \"terminal\""))
    }
}

const fn rgb(value: u32) -> ThemeColor {
    ThemeColor::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

/// Omitted roles inherit the built-in theme; unknown roles are errors.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    pub background: ThemeColor,
    pub foreground: ThemeColor,
    pub line_number: ThemeColor,
    pub current_line_number: ThemeColor,
    pub pane_separator: ThemeColor,
    pub indent_guide: ThemeColor,
    pub active_indent_guide: ThemeColor,
    pub selection: ThemeColor,
    pub status_background: ThemeColor,
    pub status_foreground: ThemeColor,
    pub overlay_background: ThemeColor,
    pub overlay_foreground: ThemeColor,
    pub overlay_border: ThemeColor,
    pub overlay_muted: ThemeColor,
    pub progress_task: ThemeColor,
    pub picker_selection: ThemeColor,
    pub picker_title: ThemeColor,
    pub picker_muted: ThemeColor,
    pub picker_accent: ThemeColor,
    pub picker_preview_line: ThemeColor,
    pub picker_icons: PickerIconTheme,
    pub completion_kind: ThemeColor,
    pub completion_detail: ThemeColor,
    pub completion_scroll_thumb: ThemeColor,
    pub search_match: ThemeColor,
    pub symbol_occurrence: ThemeColor,
    pub bracket_match: ThemeColor,
    pub syntax: SyntaxTheme,
    pub virtual_text: VirtualTextTheme,
    pub git: GitTheme,
    pub exploration: ExplorationTheme,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PickerIconTheme {
    pub rust: ThemeColor,
    pub python: ThemeColor,
    pub toml: ThemeColor,
    pub lua: ThemeColor,
    pub markdown: ThemeColor,
    pub javascript: ThemeColor,
    pub jsx: ThemeColor,
    pub typescript: ThemeColor,
    pub tsx: ThemeColor,
    pub json: ThemeColor,
    pub yaml: ThemeColor,
    pub shell: ThemeColor,
    pub bash: ThemeColor,
    pub lock: ThemeColor,
    pub text: ThemeColor,
}

impl Default for PickerIconTheme {
    fn default() -> Self {
        Theme::MACCHIATO.picker_icons
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SyntaxTheme {
    pub keyword: ThemeColor,
    pub comment: ThemeColor,
    pub string: ThemeColor,
    pub literal: ThemeColor,
    pub function: ThemeColor,
    pub r#type: ThemeColor,
    pub operator: ThemeColor,
    pub attribute: ThemeColor,
    pub punctuation: ThemeColor,
    pub property: ThemeColor,
    pub parameter: ThemeColor,
    pub receiver: ThemeColor,
    pub interpolation: ThemeColor,
    pub enum_member: ThemeColor,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct VirtualTextTheme {
    pub error_foreground: ThemeColor,
    pub error_background: ThemeColor,
    pub warn_foreground: ThemeColor,
    pub warn_background: ThemeColor,
    pub info_foreground: ThemeColor,
    pub info_background: ThemeColor,
    pub hint_foreground: ThemeColor,
    pub hint_background: ThemeColor,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GitTheme {
    pub added: ThemeColor,
    pub changed: ThemeColor,
    pub deleted: ThemeColor,
    pub added_background: ThemeColor,
    pub deleted_background: ThemeColor,
    pub added_inline: ThemeColor,
    pub changed_inline: ThemeColor,
    pub deleted_inline: ThemeColor,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ExplorationTheme {
    pub unexplored_background: ThemeColor,
    pub explored_background: ThemeColor,
    pub line_number: ThemeColor,
    pub current_line_number: ThemeColor,
}

impl Default for ExplorationTheme {
    fn default() -> Self {
        Theme::MACCHIATO.exploration
    }
}

impl Default for GitTheme {
    fn default() -> Self {
        Theme::MACCHIATO.git
    }
}

impl Default for VirtualTextTheme {
    fn default() -> Self {
        Theme::MACCHIATO.virtual_text
    }
}

impl Default for SyntaxTheme {
    fn default() -> Self {
        Theme::MACCHIATO.syntax
    }
}

impl SyntaxTheme {
    pub(crate) fn color(&self, role: Role) -> Option<ThemeColor> {
        Some(match role {
            Role::Keyword | Role::Conditional => self.keyword,
            Role::Comment => self.comment,
            Role::Todo => self.literal,
            Role::String => self.string,
            Role::Literal => self.literal,
            Role::Function | Role::QuickfixPath => self.function,
            Role::Type | Role::Module | Role::QuickfixLocation => self.r#type,
            Role::Operator => self.operator,
            Role::Attribute => self.attribute,
            Role::Punctuation => self.punctuation,
            Role::Property => self.property,
            Role::Parameter => self.parameter,
            Role::Receiver => self.receiver,
            Role::Interpolation => self.interpolation,
            Role::EnumMember => self.enum_member,
            Role::Plain | Role::Emphasis | Role::Strong => return None,
        })
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::MACCHIATO
    }
}

impl Theme {
    /// Catppuccin Macchiato UI highlight colors from catppuccin/nvim.
    pub const MACCHIATO: Self = Self {
        background: rgb(0x24273a), // Normal
        foreground: rgb(0xcad3f5),
        line_number: rgb(0x494d64),         // LineNr
        current_line_number: rgb(0xb7bdf8), // CursorLineNr
        pane_separator: rgb(0x181926),      // WinSeparator
        indent_guide: rgb(0x363a4f),        // IblIndent
        active_indent_guide: rgb(0xcad3f5), // IblScope
        selection: rgb(0x494d64),           // Visual
        status_background: rgb(0x1e2030),   // StatusLine
        status_foreground: rgb(0xcad3f5),
        overlay_background: rgb(0x1e2030), // NormalFloat
        overlay_foreground: rgb(0xcad3f5),
        overlay_border: rgb(0x8aadf4),   // FloatBorder
        overlay_muted: rgb(0x939ab7),    // Pmenu foreground
        progress_task: rgb(0xf5a97f),    // Peach
        picker_selection: rgb(0x494d64), // SnacksPickerListCursorLine
        picker_title: rgb(0xa5adcb),
        picker_muted: rgb(0x6e738d),
        picker_accent: rgb(0xf5bde6),
        picker_preview_line: rgb(0x303347),
        // The configured Snacks picker uses DevIcons' file colors as-is,
        // independently of Macchiato's syntax and muted text roles.
        picker_icons: PickerIconTheme {
            rust: rgb(0xdea584),
            python: rgb(0xffbc03),
            toml: rgb(0x9c4221),
            lua: rgb(0x51a0cf),
            markdown: rgb(0xdddddd),
            javascript: rgb(0xcbcb41),
            jsx: rgb(0x20c2e3),
            typescript: rgb(0x519aba),
            tsx: rgb(0x1354bf),
            json: rgb(0xcbcb41),
            yaml: rgb(0xd70000),
            shell: rgb(0x4d5a5e),
            bash: rgb(0x89e051),
            lock: rgb(0xbbbbbb),
            text: rgb(0x89e051),
        },
        completion_detail: rgb(0x6e738d),       // PmenuExtra
        completion_kind: rgb(0xa6da95),         // BlinkCmpKindText
        completion_scroll_thumb: rgb(0x6e738d), // BlinkCmpScrollBarThumb
        search_match: rgb(0x455c6d),            // Search
        symbol_occurrence: rgb(0x494d64),       // LspReferenceRead
        bracket_match: rgb(0x3e4257),           // MatchParen
        syntax: SyntaxTheme {
            keyword: rgb(0xc6a0f6),
            comment: rgb(0x939ab7),
            string: rgb(0xa6da95),
            literal: rgb(0xf5a97f),
            function: rgb(0x8aadf4),
            r#type: rgb(0xeed49f),
            operator: rgb(0x91d7e3),
            attribute: rgb(0xf5a97f),
            punctuation: rgb(0x939ab7),
            property: rgb(0xb7bdf8),
            parameter: rgb(0xee99a0),
            receiver: rgb(0xed8796),
            interpolation: rgb(0xf5bde6),
            enum_member: rgb(0x8bd5ca),
        },
        git: GitTheme {
            added: rgb(0xa6da95),
            changed: rgb(0xeed49f),
            deleted: rgb(0xed8796),
            added_background: rgb(0x3b474a),
            deleted_background: rgb(0x48384b),
            added_inline: rgb(0x53675b),
            changed_inline: rgb(0x323a54),
            deleted_inline: rgb(0x6c4a5b),
        },
        exploration: ExplorationTheme {
            unexplored_background: rgb(0x634832),
            explored_background: rgb(0x293c40),
            line_number: rgb(0xa3a9c1),
            current_line_number: rgb(0xe2e5fc),
        },
        virtual_text: VirtualTextTheme {
            error_foreground: rgb(0xed8796),
            error_background: rgb(0x373043),
            warn_foreground: rgb(0xeed49f),
            warn_background: rgb(0x373744),
            info_foreground: rgb(0x91d7e3),
            info_background: rgb(0x2e384a),
            hint_foreground: rgb(0x8bd5ca),
            hint_background: rgb(0x2e3848),
        },
    };

    pub fn load(path: &Path) -> io::Result<Self> {
        const MAX_BYTES: u64 = 16 * 1024;
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "theme exceeds 16 KiB",
            ));
        }
        if bytes
            .iter()
            .copied()
            .find(|byte| !byte.is_ascii_whitespace())
            != Some(b'{')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a JSON object",
            ));
        }
        serde_json::from_slice(&bytes).map_err(io::Error::from)
    }
}
