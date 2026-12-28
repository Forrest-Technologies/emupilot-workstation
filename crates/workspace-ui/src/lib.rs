//! Shared workspace content and design values, independent of the platform drawing API.
pub const PAGE: u32 = 0x101824;
pub const BAR: u32 = 0x192334;
pub const TEXT: u32 = 0xE7EEF8;
pub const MUTED: u32 = 0xAABBD0;
pub const HEADING: u32 = 0xF2F7FF;
pub const ACCENT: u32 = 0x57E5C1;
pub const BRAND: &str = "EMUPILOT   /   WORKSTATION";
pub const TITLE: &str = "Workspace";
pub const WIDTH: f32 = 600.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Create,
    Open,
    Import,
    Agent,
}
pub const HOME: [Action; 4] = [Action::Create, Action::Open, Action::Import, Action::Agent];
impl Action {
    pub fn title(self) -> &'static str {
        match self {
            Self::Create => "Create a machine",
            Self::Open => "Open a machine",
            Self::Import => "Import a machine",
            Self::Agent => "Connect an AI agent",
        }
    }
    pub fn detail(self) -> &'static str {
        match self {
            Self::Create => "Choose a guest OS, memory, disk and network",
            Self::Open => "Load a saved configuration",
            Self::Import => "Use a VMX, OVF, OVA or virtual disk",
            Self::Agent => "Get the MCP configuration for your client",
        }
    }
    pub fn shortcut(self) -> &'static str {
        match self {
            Self::Create => "Ctrl + N",
            Self::Open => "Ctrl + O",
            _ => "",
        }
    }
    pub fn colors(self) -> (u32, u32) {
        match self {
            Self::Create => (0x153638, ACCENT),
            Self::Agent => (0x242943, 0xC2C9FF),
            _ => (BAR, HEADING),
        }
    }
}
