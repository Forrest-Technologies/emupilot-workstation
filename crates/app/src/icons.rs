//! Icons, drawn on a 24 by 24 grid with SVG path syntax.

pub struct Shape {
    pub path: &'static str,
    pub color: u32,
    /// Line width; zero fills the shape.
    pub stroke: f32,
}

const fn fill(path: &'static str, color: u32) -> Shape {
    Shape { path, color, stroke: 0.0 }
}

const fn line(path: &'static str, color: u32, stroke: f32) -> Shape {
    Shape { path, color, stroke }
}

macro_rules! icons {
    ($($name:ident: [$($shape:expr),+ $(,)?],)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Icon { $($name),+ }

        impl Icon {
            #[cfg(test)]
            pub const ALL: &'static [Icon] = &[$(Icon::$name),+];

            pub fn shapes(self) -> &'static [Shape] {
                match self { $(Icon::$name => { const S: &[Shape] = &[$($shape),+]; S })+ }
            }
        }
    };
}

const INK: u32 = 0xA4B7D0;
const BLUE: u32 = 0x57E5C1;
const SKY: u32 = 0x263B55;
const GREEN: u32 = 0x79DE99;
const RED: u32 = 0xFF796F;
const AMBER: u32 = 0xFFC679;
const WHITE: u32 = 0xFFFFFF;
const PAPER: u32 = 0x293F56;

icons! {
    App: [
        fill("M4 1H20A3 3 0 0 1 23 4V20A3 3 0 0 1 20 23H4A3 3 0 0 1 1 20V4A3 3 0 0 1 4 1Z", 0x131F30),
        fill("M4 14L20 4L15 20L12 15L16 8L9 15Z", 0x57E5C1),
        fill("M5 19L8 16H11L9 19Z", 0xA3ACFF),
    ],
    Play: [fill("M6 3.5L20.5 12L6 20.5Z", GREEN)],
    Pause: [fill("M5.5 4H10V20H5.5Z M14 4H18.5V20H14Z", AMBER)],
    Error: [fill("M12 1A11 11 0 1 1 11.99 1Z",RED),line("M8 8L16 16 M16 8L8 16",0x101824,2.2)],
    Warning: [fill("M12 1L23 21H1Z",AMBER),line("M12 8V14 M12 16V18",0x101824,2.2)],
    Stop: [fill("M5 5H19V19H5Z", RED)],
    Reset: [line("M19 12A7 7 0 1 1 16.6 6.7", GREEN, 2.4), fill("M14 1.5L21 5.5L14.5 10Z", GREEN)],
    Suspend: [fill("M5 5H19V19H5Z", AMBER), fill("M10.5 8.5H13.5V15.5H10.5Z", WHITE)],
    Keys: [
        line("M2.5 6H21.5V18H2.5Z", INK, 1.6),
        line("M6 10H7 M10 10H11 M14 10H15 M18 10H18.5 M7 14H17", INK, 1.8),
    ],
    SnapTake: [
        fill("M3 7H7.5L9 4.5H15L16.5 7H21V19H3Z", INK),
        fill("M12 9A4 4 0 1 1 11.99 9Z", WHITE),
        fill("M12 11A2 2 0 1 1 11.99 11Z", INK),
        fill("M18 13H20.4V16H23.4V18.4H20.4V21.4H18V18.4H15V16H18Z", GREEN),
    ],
    SnapRevert: [
        line("M5 12A7.5 7.5 0 1 1 7.5 17.6", BLUE, 2.2),
        fill("M1 9.5H9.4L5.2 14.8Z", BLUE),
        line("M12.5 8V12.5L15.5 14.5", INK, 1.8),
    ],
    SnapManage: [
        line("M12 7V11 M5 15V11H19V15", INK, 1.6),
        fill("M9 2H15V7H9Z M2 15H8V20.5H2Z", BLUE),
        fill("M9 15H15V20.5H9Z M16 15H22V20.5H16Z", 0x7F9BB3),
    ],
    Library: [line("M2.5 4H21.5V20H2.5Z", INK, 1.6), fill("M3 4.5H9V19.5H3Z", BLUE)],
    Thumbnails: [line("M2.5 4H21.5V20H2.5Z", INK, 1.6), fill("M4.5 14H8.5V18H4.5Z M10 14H14V18H10Z M15.5 14H19.5V18H15.5Z", BLUE)],
    FullScreen: [line("M3 8.5V3H8.5 M15.5 3H21V8.5 M21 15.5V21H15.5 M8.5 21H3V15.5", INK, 2.0), fill("M7 7H17V17H7Z", BLUE)],
    Seamless: [
        line("M2.5 3H14.5V12.5H2.5Z", INK, 1.6), fill("M2.5 3H14.5V6H2.5Z", INK),
        fill("M9 10H22V21H9Z", WHITE), line("M9 10H21.5V20.5H9Z", BLUE, 1.6), fill("M9 10H21.5V13H9Z", BLUE),
    ],
    Stretch: [line("M2.5 4H21.5V20H2.5Z", INK, 1.6), line("M7 12H17 M9.5 9.5L7 12L9.5 14.5 M14.5 9.5L17 12L14.5 14.5", BLUE, 1.8)],
    Home: [fill("M12 3L22 11.5H19V21H14V15H10V21H5V11.5H2Z", BLUE)],
    Computer: [fill("M2 3.5H22V16.5H2Z", INK), fill("M4 5.5H20V14.5H4Z", SKY), fill("M10 16.5H14V19H10Z M7 19H17V21H7Z", INK)],
    VmOff: [line("M3 4.5H21V16H3Z", 0x77838F, 1.6), fill("M4.5 6H19.5V14.5H4.5Z", PAPER), fill("M10 16.5H14V19H10Z M7 19H17V20.8H7Z", 0x77838F)],
    VmOn: [
        fill("M2.2 3.7H21.8V16.8H2.2Z", INK), fill("M4 5.5H20V15H4Z", SKY), fill("M10 16.5H14V19H10Z M7 19H17V20.8H7Z", INK),
        fill("M12 10.5L23 16.8L12 23Z", GREEN),
    ],
    VmPaused: [
        fill("M2.2 3.7H21.8V16.8H2.2Z", INK), fill("M4 5.5H20V15H4Z", SKY), fill("M10 16.5H14V19H10Z M7 19H17V20.8H7Z", INK),
        fill("M12.5 12H16V22H12.5Z M18 12H21.5V22H18Z", AMBER),
    ],
    VmSuspended: [
        fill("M2.2 3.7H21.8V16.8H2.2Z", INK), fill("M4 5.5H20V15H4Z", SKY), fill("M10 16.5H14V19H10Z M7 19H17V20.8H7Z", INK),
        fill("M12.5 12.5H22V22H12.5Z", AMBER),
    ],
    NewVm: [
        fill("M2 4H20V17H2Z", INK), fill("M4 6H18V15H4Z", SKY), fill("M8.5 17H13.5V19.5H8.5Z M6 19.5H16V21H6Z", INK),
        fill("M17 11H20V15H24V18H20V22H17V18H13V15H17Z", GREEN),
    ],
    Open: [fill("M2 5H9L11 7.5H20V10H6L2 19Z", 0xC9912B), fill("M6.5 10.5H23L19 20H2.5Z", 0xF0C05A)],
    Folder: [fill("M2 4H9L11 6.5H22V19H2Z", 0xC9912B), fill("M2 9H22V19H2Z", 0xF0C05A)],
    File: [fill("M5 2H14L19 7V22H5Z", INK), fill("M14 2L19 7H14Z", SKY), line("M8 12H16 M8 15.5H16", SKY, 1.4)],
    SharedFolder: [
        fill("M2 4H9L11 6.5H22V19H2Z", 0xC9912B), fill("M2 9H22V19H2Z", 0xF0C05A),
        line("M8.5 16L15.5 12.5 M8.5 16L15.5 19.5", BLUE, 1.6),
        fill("M8.5 13.6A2.4 2.4 0 1 1 8.49 13.6Z M15.8 10A2.4 2.4 0 1 1 15.79 10Z M15.8 17.2A2.4 2.4 0 1 1 15.79 17.2Z", BLUE),
    ],
    Import: [fill("M4 13H7V18H17V13H20V21H4Z", INK), fill("M10.5 2H13.5V9H18L12 15.5L6 9H10.5Z", BLUE)],
    Settings: [
        line("M3 6H21 M3 12H21 M3 18H21", INK, 1.8),
        fill("M8 3.5A2.5 2.5 0 1 1 7.99 3.5Z M16 9.5A2.5 2.5 0 1 1 15.99 9.5Z M9 15.5A2.5 2.5 0 1 1 8.99 15.5Z", BLUE),
    ],
    Memory: [
        fill("M2 6H22V16H2Z", 0x3B8C52), fill("M4.5 8H8V12.5H4.5Z M10.2 8H13.8V12.5H10.2Z M16 8H19.5V12.5H16Z", 0x22302A),
        fill("M3.5 16H11V18.5H3.5Z M13 16H20.5V18.5H13Z", 0xD6B24A),
    ],
    Cpu: [
        line("M8 2V5 M12 2V5 M16 2V5 M8 19V22 M12 19V22 M16 19V22 M2 8H5 M2 12H5 M2 16H5 M19 8H22 M19 12H22 M19 16H22", 0x8A97A3, 1.4),
        fill("M4.5 4.5H19.5V19.5H4.5Z", INK), fill("M8.5 8.5H15.5V15.5H8.5Z", 0x9FC3DF),
    ],
    Disk: [
        fill("M4 3H20L22 14H2Z", 0xAAB5BF), fill("M2 14H22V21H2Z", INK), fill("M16.5 16.3H19V18.7H16.5Z", 0x6FD36F),
        line("M5 17.5H12", 0xAAB5BF, 1.4),
    ],
    Cd: [
        fill("M12 2A10 10 0 1 1 11.99 2Z", 0xB9C4CE), fill("M12 2A10 10 0 0 1 20.7 7L13.7 11A2 2 0 0 0 12 10Z", 0xE3EAF0),
        fill("M12 8.5A3.5 3.5 0 1 1 11.99 8.5Z", INK), fill("M12 10.3A1.7 1.7 0 1 1 11.99 10.3Z", WHITE),
    ],
    Network: [
        line("M12 9V13 M5.5 16V13H18.5V16", INK, 1.6),
        fill("M7.5 2.5H16.5V9H7.5Z", BLUE), fill("M9 4H15V7.5H9Z", SKY),
        fill("M2 16H9V21H2Z M15 16H22V21H15Z", BLUE), fill("M3.4 17.2H7.6V19.8H3.4Z M16.4 17.2H20.6V19.8H16.4Z", SKY),
    ],
    Usb: [
        line("M12 20V6 M12 16L6.5 12.5V9.5 M12 13.5L17.5 10V8", INK, 1.8),
        fill("M12 1.5L15 6.5H9Z M12 18A2.4 2.4 0 1 1 11.99 18Z M6.5 6A2 2 0 1 1 6.49 6Z M15.7 4.5H19.3V8H15.7Z", INK),
    ],
    Sound: [fill("M3 9H7.5L13 4V20L7.5 15H3Z", INK), line("M16 9A4.5 4.5 0 0 1 16 15 M18.5 6A8.5 8.5 0 0 1 18.5 18", BLUE, 1.8)],
    Display: [fill("M2 3.5H22V17H2Z", INK), fill("M4 5.5H20V15H4Z", 0x4C95CF), fill("M4 15L20 5.5V15Z", 0x7FB6E1), fill("M9.5 17H14.5V19H9.5Z M7 19H17V21H7Z", INK)],
    Floppy: [
        fill("M4 3H17L21 7V21H4Z", INK),
        fill("M8 3H16V9H8Z", SKY),
        fill("M12.8 4.2H14.8V7.8H12.8Z", INK),
        fill("M7 12.5H18V21H7Z", WHITE),
        line("M9 15H16 M9 18H16", INK, 1.2),
    ],
    Serial: [fill("M2 7H22L19.5 17H4.5Z", INK), fill("M6 9.3H8V11H6Z M9.3 9.3H11.3V11H9.3Z M12.7 9.3H14.7V11H12.7Z M16 9.3H18V11H16Z M7.5 13H9.5V14.7H7.5Z M11 13H13V14.7H11Z M14.5 13H16.5V14.7H14.5Z", SKY)],
    Snapshot: [fill("M3 7H7.5L9 4.5H15L16.5 7H21V19H3Z", 0x5C6C7A), fill("M12 9A4 4 0 1 1 11.99 9Z", SKY), fill("M12 11A2 2 0 1 1 11.99 11Z", 0x5C6C7A)],
    YouAreHere: [fill("M12 2A7 7 0 0 1 19 9C19 14 12 22 12 22C12 22 5 14 5 9A7 7 0 0 1 12 2Z", RED), fill("M12 6.5A2.5 2.5 0 1 1 11.99 6.5Z", WHITE)],
    Agent: [
        line("M12 5V2.5", 0xE8F1F9, 1.8), fill("M12 0.8A1.7 1.7 0 1 1 11.99 0.8Z M4 6H20V19H4Z M1 10H3V15H1Z M21 10H23V15H21Z", 0xE8F1F9),
        fill("M8.6 9.4A1.7 1.7 0 1 1 8.59 9.4Z M15.4 9.4A1.7 1.7 0 1 1 15.39 9.4Z M8 15H16V16.6H8Z", 0x12466F),
    ],
    Lock: [line("M8 11V7.5A4 4 0 0 1 16 7.5V11", INK, 2.0), fill("M5 10.5H19V21H5Z", INK), fill("M10.8 14H13.2V18H10.8Z", SKY)],
    Unlocked: [line("M8 11V6.5A4 4 0 0 1 15.8 5.2", AMBER, 2.0), fill("M5 10.5H19V21H5Z", AMBER), fill("M10.8 14H13.2V18H10.8Z", SKY)],
    Step: [fill("M4 4L14 12L4 20Z", GREEN), fill("M16 4H19.5V20H16Z", GREEN)],
    Refresh: [line("M19 12A7 7 0 1 1 16.6 6.7", INK, 2.2), fill("M14 1.5L21 5.5L14.5 10Z", INK)],
    Board: [
        fill("M2 5H22V17H2Z", 0x5C6C7A), fill("M5 8H11V14H5Z", INK),
        line("M14 8.5H19 M14 11H19 M14 13.5H17", 0x9FC3DF, 1.4), line("M5 17V20 M8 17V20 M11 17V20 M14 17V20", AMBER, 1.6),
    ],
    Firmware: [
        line("M8 3V6 M12 3V6 M16 3V6 M8 18V21 M12 18V21 M16 18V21", 0x8A97A3, 1.6), fill("M3 6H21V18H3Z", INK),
        line("M6.5 10H17.5 M6.5 14H13", SKY, 1.6),
    ],
    Compass: [
        line("M12 2A10 10 0 1 1 11.99 2Z", INK, 1.8),
        fill("M16.5 7.5L13.5 13.5L10.5 10.5Z", BLUE), fill("M7.5 16.5L10.5 10.5L13.5 13.5Z", 0x7F9BB3),
    ],
    Search: [line("M10 3.5A6.5 6.5 0 1 1 9.99 3.5Z M15 15L21 21", 0x77838F, 2.0)],
    Close: [line("M6 6L18 18 M18 6L6 18", INK, 2.0)],
    Maximize: [line("M5 5H19V19H5Z",INK,1.7)],
    Minimize: [line("M5 17H19", INK, 2.0)],
    RestoreDown: [line("M4 8H16V20H4Z M8 8V4H20V16H16", INK, 1.8)],
    Pin: [fill("M8 2H16V4L14.5 5.5V11L18 14.5V16H6V14.5L9.5 11V5.5L8 4Z", INK), line("M12 16V22", INK, 1.8)],
    ChevronDown: [line("M6 9.5L12 15.5L18 9.5", INK, 2.0)],
    ChevronRight: [line("M9.5 6L15.5 12L9.5 18", INK, 2.0)],
    Tools: [fill("M14.5 3A6 6 0 0 1 21 9A6 6 0 0 1 13.5 14.7L6.5 21.5L2.5 17.5L9.4 10.6A6 6 0 0 1 14.5 3Z", 0x7F8C98), fill("M16 3.2L13.5 7.5L16.5 10.5L20.8 8A6 6 0 0 0 16 3.2Z", WHITE)],
    Info: [fill("M12 2A10 10 0 1 1 11.99 2Z", BLUE), fill("M10.8 10H13.2V18H10.8Z M12 5.8A1.5 1.5 0 1 1 11.99 5.8Z", 0x101824)],
}
