//! Runs Linux systems next to Android: their programs run on the kernel of the device, without root, and see a file
//! system, users and processes of their own.
//!
//! A space is a folder with a Linux system in it. The programs in it run at full speed. Only when they name a file, a
//! socket or a user, they stop for a moment, and the request is changed so that it means the right thing on the device.
//!
//! A space is no sandbox. Its programs have all the rights of the app, and use them in a more familiar way.

pub mod desktop;
pub mod images;
pub mod space;

macro_rules! only {
    ($condition:meta: $($item:item)*) => { $(#[cfg($condition)] $item)* };
}

only! { any(target_os = "linux", target_os = "android"):
    pub mod phone;
    pub mod power;
    pub mod pty;
    pub mod sys;
    pub mod tree;
    pub mod unpack;
    pub mod users;
}

// Following programs from one system call to the next is different for every processor.
only! { all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64"):
    mod calls;
    mod elf;
    mod filter;
    mod load;
    mod pace;
    pub mod trace;
}
