//! 資源の上限(rlimit)。getrlimit / setrlimit / prlimit64 で読み書きする。
//!
//! 上限は資源ごとに「今の上限(soft、rlim_cur)」と「上げられる限界(hard、rlim_max)」の 2 つ。
//! プロセスはだれでも soft を hard までのあいだで変えられ、hard を下げられる。
//! hard を上げられるのは root だけ。プロセスごとに持ち、スレッドは共有し、fork は写す。
//!
//! 今、Pi-OS が本当に効かせているのは `RLIMIT_NOFILE`(開けるファイルの数)だけ。ほかは
//! 覚えて答えるだけ(プログラムは上限を調べて、それに合わせて動くことが多いので、答えられることが大事)。

use crate::Errno;

pub const RLIMIT_STACK: usize = 3;
pub const RLIMIT_CORE: usize = 4;
pub const RLIMIT_NOFILE: usize = 7;
/// 資源の種類の数(RLIM_NLIMITS)
pub const COUNT: usize = 16;
pub const INFINITY: u64 = u64::MAX;

/// 1 つの資源の上限
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub cur: u64,
    pub max: u64,
}

#[derive(Debug, Clone)]
pub struct Limits([Limit; COUNT]);

impl Default for Limits {
    /// Linux の既定に近い値。NOFILE は fd の表の大きさ
    fn default() -> Self {
        let mut l = [Limit {
            cur: INFINITY,
            max: INFINITY,
        }; COUNT];
        l[RLIMIT_STACK].cur = 8 << 20;
        l[RLIMIT_CORE].cur = 0;
        let fds = crate::fs::vfs::MAX_FDS as u64;
        l[RLIMIT_NOFILE] = Limit { cur: fds, max: fds };
        Self(l)
    }
}

impl Limits {
    pub fn get(&self, resource: usize) -> Result<Limit, Errno> {
        self.0.get(resource).copied().ok_or(Errno::EINVAL)
    }

    /// 上限を変える。`privileged` は root か(hard を上げてよいか)
    pub fn set(&mut self, resource: usize, new: Limit, privileged: bool) -> Result<(), Errno> {
        let old = self.get(resource)?;
        if new.cur > new.max {
            return Err(Errno::EINVAL);
        }
        if new.max > old.max && !privileged {
            return Err(Errno::EPERM);
        }
        // 開けるファイルの数は、fd の表より大きくできない(Linux の nr_open と同じ)
        if resource == RLIMIT_NOFILE && new.max > crate::fs::vfs::MAX_FDS as u64 {
            return Err(Errno::EPERM);
        }
        self.0[resource] = new;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anyone_can_lower_but_only_root_can_raise_the_hard_limit() {
        let mut l = Limits::default();
        let low = Limit { cur: 1, max: 2 };
        l.set(RLIMIT_STACK, low, false).unwrap();
        assert_eq!(l.get(RLIMIT_STACK), Ok(low));
        let high = Limit { cur: 1, max: 3 };
        assert_eq!(l.set(RLIMIT_STACK, high, false), Err(Errno::EPERM));
        l.set(RLIMIT_STACK, high, true).unwrap();
        assert_eq!(l.get(COUNT), Err(Errno::EINVAL));
    }
}
