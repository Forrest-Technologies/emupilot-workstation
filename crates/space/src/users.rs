//! Who a program of a space believes to be. On the device, all of them are the app.

use crate::sys::Errno;

/// The four numbers that Linux keeps for the user, and again for the group: real, effective, saved, and for files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ids {
    pub real: u32,
    pub effective: u32,
    pub saved: u32,
    pub files: u32,
}

/// Leaves a number as it is.
const SAME: u32 = u32::MAX;

impl Ids {
    pub fn all(id: u32) -> Self {
        Self { real: id, effective: id, saved: id, files: id }
    }

    fn has(&self, id: u32) -> bool {
        [self.real, self.effective, self.saved].contains(&id)
    }

    /// `setuid`: for good when root does it.
    fn set(&mut self, id: u32, root: bool) -> Result<(), Errno> {
        if root {
            *self = Self::all(id);
        } else if self.has(id) {
            (self.effective, self.files) = (id, id);
        } else {
            return Err(libc::EPERM);
        }
        Ok(())
    }

    /// `setreuid`
    fn set_two(&mut self, real: u32, effective: u32, root: bool) -> Result<(), Errno> {
        let before = *self;
        if !root && ((real != SAME && real != self.real && real != self.effective) || (effective != SAME && !self.has(effective))) {
            return Err(libc::EPERM);
        }
        if real != SAME {
            self.real = real;
        }
        if effective != SAME {
            self.effective = effective;
        }
        if real != SAME || (effective != SAME && effective != before.real) {
            self.saved = self.effective;
        }
        self.files = self.effective;
        Ok(())
    }

    /// `setresuid`
    fn set_three(&mut self, ids: [u32; 3], root: bool) -> Result<(), Errno> {
        if !root && ids.iter().any(|id| *id != SAME && !self.has(*id)) {
            return Err(libc::EPERM);
        }
        for (id, at) in ids.into_iter().zip([&mut self.real, &mut self.effective, &mut self.saved]) {
            if id != SAME {
                *at = id;
            }
        }
        self.files = self.effective;
        Ok(())
    }

    /// `setfsuid`, which says who it was before and never fails.
    fn set_files(&mut self, id: u32, root: bool) -> u32 {
        let before = self.files;
        if id != SAME && (root || self.has(id) || id == self.files) {
            self.files = id;
        }
        before
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub user: Ids,
    pub group: Ids,
    pub groups: Vec<u32>,
    /// It has asked to stay powerful when it becomes somebody else.
    pub keeps: bool,
    /// It is somebody else now, and still powerful.
    pub kept: bool,
}

impl User {
    pub fn new(user: u32, group: u32, groups: Vec<u32>) -> Self {
        Self { user: Ids::all(user), group: Ids::all(group), groups, keeps: false, kept: false }
    }

    pub fn is_root(&self) -> bool {
        self.user.effective == 0
    }

    /// May do what only root may do otherwise, such as becoming somebody else.
    pub fn is_powerful(&self) -> bool {
        self.is_root() || self.kept
    }

    /// Nothing is kept for a new program.
    pub fn renew(&mut self) {
        (self.keeps, self.kept) = (false, false);
    }

    /// Answers a system call about users that needs no memory. `None` for any other call.
    pub fn answer(&mut self, call: i64, args: &[u64]) -> Option<Result<i64, Errno>> {
        let root = self.is_powerful();
        let result = self.change(call, args, root)?;
        if root && !self.is_root() && !self.kept {
            self.kept = self.keeps;
        }
        Some(result)
    }

    fn change(&mut self, call: i64, args: &[u64], root: bool) -> Option<Result<i64, Errno>> {
        let [a, b, c] = [args[0] as u32, args[1] as u32, args[2] as u32];
        let done = |result: Result<(), Errno>| Some(result.map(|()| 0));
        match call {
            libc::SYS_getuid => Some(Ok(self.user.real.into())),
            libc::SYS_geteuid => Some(Ok(self.user.effective.into())),
            libc::SYS_getgid => Some(Ok(self.group.real.into())),
            libc::SYS_getegid => Some(Ok(self.group.effective.into())),
            libc::SYS_setuid => done(self.user.set(a, root)),
            libc::SYS_setgid => done(self.group.set(a, root)),
            libc::SYS_setreuid => done(self.user.set_two(a, b, root)),
            libc::SYS_setregid => done(self.group.set_two(a, b, root)),
            libc::SYS_setresuid => done(self.user.set_three([a, b, c], root)),
            libc::SYS_setresgid => done(self.group.set_three([a, b, c], root)),
            libc::SYS_setfsuid => Some(Ok(self.user.set_files(a, root).into())),
            libc::SYS_setfsgid => Some(Ok(self.group.set_files(a, root).into())),
            libc::SYS_capset => Some(Ok(0)),
            _ => None,
        }
    }

    /// Whether this user would be allowed to use a file like that.
    pub fn may(&self, mode: u32, owner: u32, group: u32, how: u32, effective: bool) -> bool {
        let (user, own) = if effective { (self.user.effective, self.group.effective) } else { (self.user.real, self.group.real) };
        if user == 0 {
            // Root may do everything, except run what nobody can run.
            return how & 1 == 0 || mode & 0o111 != 0 || mode & libc::S_IFMT == libc::S_IFDIR;
        }
        let bits = if user == owner {
            mode >> 6
        } else if own == group || self.groups.contains(&group) {
            mode >> 3
        } else {
            mode
        };
        bits & how == how
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_that_gives_up_cannot_come_back() {
        let mut user = User::new(0, 0, vec![0]);
        assert_eq!(user.answer(libc::SYS_setresgid, &[42, 42, 42]), Some(Ok(0)));
        assert_eq!(user.answer(libc::SYS_setresuid, &[42, 42, 42]), Some(Ok(0)));
        // This is what apt checks after it has become somebody else.
        assert_eq!(user.answer(libc::SYS_setuid, &[0, 0, 0]), Some(Err(libc::EPERM)));
        assert_eq!(user.answer(libc::SYS_geteuid, &[0, 0, 0]), Some(Ok(42)));
        assert_eq!(user.answer(libc::SYS_openat, &[0, 0, 0]), None);
    }

    #[test]
    fn a_user_can_go_back_and_forth_while_root_is_saved() {
        let mut user = User::new(0, 0, vec![]);
        let same = u64::from(SAME);
        user.answer(libc::SYS_setresuid, &[same, 7, same]).unwrap().unwrap();
        assert_eq!((user.user.real, user.user.effective, user.user.saved, user.user.files), (0, 7, 0, 7));
        assert!(!user.is_root());
        user.answer(libc::SYS_setreuid, &[same, 0, 0]).unwrap().unwrap();
        assert!(user.is_root());
        assert_eq!(user.answer(libc::SYS_setfsuid, &[9, 0, 0]), Some(Ok(0)));
        assert_eq!(user.answer(libc::SYS_setfsuid, &[same, 0, 0]), Some(Ok(9)));
    }

    #[test]
    fn power_can_be_kept_for_a_moment() {
        // As setpriv does it: the user first, and the group after that.
        let mut user = User::new(0, 0, vec![]);
        user.keeps = true;
        assert_eq!(user.answer(libc::SYS_setresuid, &[6, 6, 6]), Some(Ok(0)));
        assert_eq!(user.answer(libc::SYS_setresgid, &[12, 12, 12]), Some(Ok(0)));
        assert!(user.is_powerful() && !user.is_root());
        user.renew();
        assert_eq!(user.answer(libc::SYS_setresgid, &[0, 0, 0]), Some(Err(libc::EPERM)));
    }

    #[test]
    fn modes_mean_something_to_everyone_but_root() {
        let me = User::new(1000, 1000, vec![50]);
        assert!(me.may(0o600, 1000, 0, 6, true) && !me.may(0o600, 0, 0, 4, true));
        assert!(me.may(0o040, 0, 50, 4, true) && !me.may(0o070, 1000, 50, 4, true), "the owner counts first");
        let root = User::new(0, 0, vec![]);
        assert!(root.may(0, 1000, 0, 6, true) && !root.may(0o600, 0, 0, 1, true));
    }
}
