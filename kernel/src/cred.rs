//! 資格情報(誰として動いているか)と、ファイルの権限の確認(ADR-0005)。
//!
//! Linux と同じ形:プロセスは実 / 実効のユーザー ID とグループ ID、補助グループを持つ。
//! 権限の確認には実効 ID を使う。uid 0(root)は読み書きの確認を通り抜ける。

use crate::Errno;
use crate::fs::vfs::Stat;
use alloc::vec::Vec;
use core::ops::BitOr;

/// 求める操作(読み・書き・実行の組み合わせ)。値はパーミッションのビットと同じ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access(u32);

impl Access {
    pub const READ: Self = Self(0o4);
    pub const WRITE: Self = Self(0o2);
    pub const EXEC: Self = Self(0o1);
    pub const NONE: Self = Self(0);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Access {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// シグナルを受ける側の確認に使う ID(実と保存)。プロセスの表がスレッドごとに持つ
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ids {
    pub uid: u32,
    pub suid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    /// 実ユーザー ID(誰が動かしたか)
    pub uid: u32,
    /// 実効ユーザー ID(権限の確認に使う)
    pub euid: u32,
    /// 保存ユーザー ID(setuid のプログラムが、一度手放した実効 ID に戻るためにとっておく)
    pub suid: u32,
    pub gid: u32,
    pub egid: u32,
    pub sgid: u32,
    /// 補助グループ
    pub groups: Vec<u32>,
}

impl Credentials {
    pub fn root() -> Self {
        Self::user(0, 0)
    }

    pub fn user(uid: u32, gid: u32) -> Self {
        Self {
            uid,
            euid: uid,
            suid: uid,
            gid,
            egid: gid,
            sgid: gid,
            groups: Vec::new(),
        }
    }

    /// ID を変える権限があるか(Linux の CAP_SETUID / CAP_SETGID。ここでは実効 uid が 0)
    fn privileged(&self) -> bool {
        self.euid == 0
    }

    /// setuid(uid)。root なら 3 つとも変える。そうでなければ、実か保存の ID に実効だけを変える
    pub fn set_uid(&mut self, uid: u32) -> Result<(), Errno> {
        let p = self.privileged();
        set_id(p, (&mut self.uid, &mut self.euid, &mut self.suid), uid)
    }

    /// setreuid(ruid, euid)。None(-1)は変えない
    pub fn set_reuid(&mut self, r: Option<u32>, e: Option<u32>) -> Result<(), Errno> {
        let p = self.privileged();
        set_re(p, (&mut self.uid, &mut self.euid, &mut self.suid), r, e)
    }

    /// setresuid(ruid, euid, suid)
    pub fn set_resuid(
        &mut self,
        r: Option<u32>,
        e: Option<u32>,
        s: Option<u32>,
    ) -> Result<(), Errno> {
        let p = self.privileged();
        set_res(p, (&mut self.uid, &mut self.euid, &mut self.suid), r, e, s)
    }

    pub fn set_gid(&mut self, gid: u32) -> Result<(), Errno> {
        let p = self.privileged();
        set_id(p, (&mut self.gid, &mut self.egid, &mut self.sgid), gid)
    }

    pub fn set_regid(&mut self, r: Option<u32>, e: Option<u32>) -> Result<(), Errno> {
        let p = self.privileged();
        set_re(p, (&mut self.gid, &mut self.egid, &mut self.sgid), r, e)
    }

    pub fn set_resgid(
        &mut self,
        r: Option<u32>,
        e: Option<u32>,
        s: Option<u32>,
    ) -> Result<(), Errno> {
        let p = self.privileged();
        set_res(p, (&mut self.gid, &mut self.egid, &mut self.sgid), r, e, s)
    }

    /// setgroups:補助グループを入れ替える(root だけ)
    pub fn set_groups(&mut self, groups: Vec<u32>) -> Result<(), Errno> {
        if !self.privileged() {
            return Err(Errno::EPERM);
        }
        self.groups = groups;
        Ok(())
    }

    /// `stat` のファイルを実行するときの切り替え。setuid ビットなら実効をファイルの所有者に、
    /// setgid ビットならグループに。保存 ID は、いつも新しい実効 ID にそろえる
    pub fn exec_file(&mut self, stat: &Stat) {
        const S_ISUID: u32 = 0o4000;
        const S_ISGID: u32 = 0o2000;
        if stat.mode & S_ISUID != 0 {
            self.euid = stat.uid;
        }
        // グループの実行ビットがない setgid は、強制ロックの印なので切り替えない(Linux と同じ)
        if stat.mode & S_ISGID != 0 && stat.mode & 0o010 != 0 {
            self.egid = stat.gid;
        }
        self.suid = self.euid;
        self.sgid = self.egid;
    }

    /// シグナルの確認に使う、このスレッドの ID
    pub fn ids(&self) -> Ids {
        Ids {
            uid: self.uid,
            suid: self.suid,
        }
    }

    /// ID が `target` のスレッドにシグナルを送ってよいか。自分の実か実効 ID が、相手の実か
    /// 保存 ID と同じならよい(setuid のプログラムも、動かした人は止められる)。root は誰にでも
    pub fn may_signal(&self, target: Ids) -> bool {
        self.privileged()
            || [self.uid, self.euid]
                .iter()
                .any(|me| *me == target.uid || *me == target.suid)
    }

    fn in_group(&self, gid: u32) -> bool {
        self.egid == gid || self.groups.contains(&gid)
    }

    /// `stat` のファイルに `want` の操作をしてよいか。
    pub fn check(&self, stat: &Stat, want: Access) -> Result<(), Errno> {
        if self.euid == 0 {
            // root でも、実行はどれかの実行ビットが立っているときだけ
            let any_exec = stat.mode & 0o111 != 0;
            return if !want.contains(Access::EXEC) || any_exec {
                Ok(())
            } else {
                Err(Errno::EACCES)
            };
        }
        // 所有者 → グループ → その他の順に、最初に当てはまった3ビットだけを見る
        let bits = if self.euid == stat.uid {
            stat.mode >> 6
        } else if self.in_group(stat.gid) {
            stat.mode >> 3
        } else {
            stat.mode
        } & 0o7;
        if Access(bits).contains(want) {
            Ok(())
        } else {
            Err(Errno::EACCES)
        }
    }
}

/// 実・実効・保存の 3 つの ID
type IdSlots<'a> = (&'a mut u32, &'a mut u32, &'a mut u32);

fn set_id(privileged: bool, (r, e, s): IdSlots, id: u32) -> Result<(), Errno> {
    if privileged {
        (*r, *e, *s) = (id, id, id);
    } else if id == *r || id == *s {
        *e = id;
    } else {
        return Err(Errno::EPERM);
    }
    Ok(())
}

fn set_re(
    privileged: bool,
    (r, e, s): IdSlots,
    new_r: Option<u32>,
    new_e: Option<u32>,
) -> Result<(), Errno> {
    if !privileged {
        // 実は「実か実効」に、実効は「実・実効・保存」のどれかにだけ
        let ok_r = new_r.is_none_or(|x| x == *r || x == *e);
        let ok_e = new_e.is_none_or(|x| x == *r || x == *e || x == *s);
        if !(ok_r && ok_e) {
            return Err(Errno::EPERM);
        }
    }
    let old_r = *r;
    if let Some(x) = new_r {
        *r = x;
    }
    if let Some(x) = new_e {
        *e = x;
    }
    // 実を変えたか、実効を元の実と違う値にしたら、保存は新しい実効にする
    if new_r.is_some() || new_e.is_some_and(|x| x != old_r) {
        *s = *e;
    }
    Ok(())
}

fn set_res(
    privileged: bool,
    (r, e, s): IdSlots,
    new_r: Option<u32>,
    new_e: Option<u32>,
    new_s: Option<u32>,
) -> Result<(), Errno> {
    let held = [*r, *e, *s];
    if !privileged
        && [new_r, new_e, new_s]
            .iter()
            .flatten()
            .any(|x| !held.contains(x))
    {
        return Err(Errno::EPERM);
    }
    for (slot, new) in [(r, new_r), (e, new_e), (s, new_s)] {
        if let Some(x) = new {
            *slot = x;
        }
    }
    Ok(())
}

impl Default for Credentials {
    fn default() -> Self {
        Self::root()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Errno;
    use crate::fs::vfs::{FileKind, Stat};

    fn file(mode: u32, uid: u32, gid: u32) -> Stat {
        Stat {
            kind: FileKind::Regular,
            mode,
            size: 0,
            ino: 1,
            uid,
            gid,
            ..Default::default()
        }
    }

    fn user(uid: u32, gid: u32) -> Credentials {
        Credentials::user(uid, gid)
    }

    const R: Access = Access::READ;
    const W: Access = Access::WRITE;
    const X: Access = Access::EXEC;

    #[test]
    fn owner_group_and_other_bits_are_used_in_that_order() {
        let f = file(0o640, 1000, 100);
        assert_eq!(user(1000, 100).check(&f, R | W), Ok(()), "owner: rw-");
        assert_eq!(user(1000, 100).check(&f, X), Err(Errno::EACCES));
        assert_eq!(user(2000, 100).check(&f, R), Ok(()), "group: r--");
        assert_eq!(user(2000, 100).check(&f, W), Err(Errno::EACCES));
        assert_eq!(
            user(3000, 300).check(&f, R),
            Err(Errno::EACCES),
            "other: ---"
        );
    }

    #[test]
    fn owner_bits_win_even_when_group_bits_would_allow() {
        // 所有者には読みを許さず、グループには許す。所有者本人は読めない(Linux と同じ)
        let f = file(0o040, 1000, 100);
        assert_eq!(user(1000, 100).check(&f, R), Err(Errno::EACCES));
        assert_eq!(user(2000, 100).check(&f, R), Ok(()));
    }

    #[test]
    fn supplementary_groups_count_as_group_membership() {
        let f = file(0o040, 0, 50);
        let mut c = user(1000, 100);
        assert_eq!(c.check(&f, R), Err(Errno::EACCES));
        c.groups.push(50);
        assert_eq!(c.check(&f, R), Ok(()));
    }

    #[test]
    fn root_bypasses_read_and_write_but_needs_some_exec_bit() {
        let root = Credentials::root();
        assert_eq!(root.check(&file(0o000, 1000, 100), R | W), Ok(()));
        assert_eq!(root.check(&file(0o644, 1000, 100), X), Err(Errno::EACCES));
        assert_eq!(root.check(&file(0o010, 1000, 100), X), Ok(()));
    }

    #[test]
    fn effective_ids_decide_access() {
        let mut c = user(1000, 100);
        c.euid = 0;
        assert_eq!(
            c.check(&file(0o000, 5, 5), R),
            Ok(()),
            "euid 0 acts as root"
        );
    }

    fn ids(c: &Credentials) -> (u32, u32, u32) {
        (c.uid, c.euid, c.suid)
    }

    fn gids(c: &Credentials) -> (u32, u32, u32) {
        (c.gid, c.egid, c.sgid)
    }

    #[test]
    fn root_setuid_changes_all_three_ids_for_good() {
        // root が setuid すると、実・実効・保存がすべて変わる(root には戻れない:ログインの形)
        let mut c = Credentials::root();
        c.set_uid(1000).unwrap();
        assert_eq!(ids(&c), (1000, 1000, 1000));
        assert_eq!(c.set_uid(0), Err(Errno::EPERM));
    }

    #[test]
    fn a_user_can_setuid_only_to_its_real_or_saved_id() {
        // setuid ビットのプログラム(実 1000、実効と保存 0)は、実効だけを行き来できる
        let mut c = user(1000, 100);
        c.euid = 0;
        c.suid = 0;
        c.set_reuid(None, Some(1000)).unwrap();
        assert_eq!(ids(&c), (1000, 1000, 0), "実が変わらないので保存は残る");
        c.set_uid(0).unwrap();
        assert_eq!(ids(&c), (1000, 0, 0), "保存の 0 に戻れる");
        // 実効が root の間の setuid は、全部を変える
        c.set_uid(1000).unwrap();
        assert_eq!(ids(&c), (1000, 1000, 1000));
        assert_eq!(c.set_uid(2000), Err(Errno::EPERM));
    }

    #[test]
    fn setreuid_sets_the_saved_id_when_the_real_id_changes() {
        let mut c = Credentials::root();
        c.set_reuid(Some(1000), Some(2000)).unwrap();
        assert_eq!(ids(&c), (1000, 2000, 2000));
        // 一般ユーザー:実は実か実効に、実効は実・実効・保存のどれかにだけ
        assert_eq!(c.set_reuid(Some(3000), None), Err(Errno::EPERM));
        c.set_reuid(Some(2000), Some(1000)).unwrap();
        assert_eq!(ids(&c), (2000, 1000, 1000));
    }

    #[test]
    fn setresuid_lets_a_user_shuffle_its_three_ids() {
        let mut c = user(1000, 100);
        c.suid = 2000;
        c.set_resuid(Some(2000), None, Some(1000)).unwrap();
        assert_eq!(ids(&c), (2000, 1000, 1000));
        assert_eq!(
            c.set_resuid(None, Some(3000), None),
            Err(Errno::EPERM),
            "持っていない ID にはなれない"
        );
        assert_eq!(ids(&c), (2000, 1000, 1000), "失敗したら何も変えない");
    }

    #[test]
    fn group_ids_follow_the_same_rules_but_privilege_comes_from_the_uid() {
        // グループを変える権限は、実効ユーザー ID が 0 かで決まる
        let mut c = Credentials::root();
        c.set_gid(100).unwrap();
        assert_eq!(gids(&c), (100, 100, 100));
        c.set_resgid(Some(5), Some(6), Some(7)).unwrap();
        assert_eq!(gids(&c), (5, 6, 7));
        let mut u = user(1000, 100);
        assert_eq!(u.set_gid(0), Err(Errno::EPERM));
        u.set_regid(None, Some(100)).unwrap();
        assert_eq!(u.set_resgid(None, None, Some(1)), Err(Errno::EPERM));
    }

    #[test]
    fn only_root_can_set_the_supplementary_groups() {
        let mut c = Credentials::root();
        c.set_groups(alloc::vec![10, 20]).unwrap();
        assert_eq!(c.groups, [10, 20]);
        c.set_uid(1000).unwrap();
        assert_eq!(c.set_groups(alloc::vec![0]), Err(Errno::EPERM));
        assert_eq!(c.groups, [10, 20], "グループは setuid の後も残る");
    }

    #[test]
    fn executing_a_setuid_file_runs_as_its_owner() {
        // setuid ビット(04000)のファイルを実行すると、実効と保存がファイルの所有者になる
        let mut c = user(1000, 100);
        c.exec_file(&file(0o4755, 0, 0));
        assert_eq!(ids(&c), (1000, 0, 0));
        assert_eq!(gids(&c), (100, 100, 100));
        // setgid ビット(02000)はグループ
        let mut c = user(1000, 100);
        c.exec_file(&file(0o2755, 0, 50));
        assert_eq!(ids(&c), (1000, 1000, 1000));
        assert_eq!(gids(&c), (100, 50, 50));
        // 普通のファイル:保存 ID が実効 ID にそろう
        let mut c = user(1000, 100);
        c.euid = 7;
        c.exec_file(&file(0o755, 0, 0));
        assert_eq!(ids(&c), (1000, 7, 7));
    }

    #[test]
    fn a_user_may_signal_only_processes_of_the_same_user() {
        // 送る側の実か実効 ID が、相手の実か保存 ID と同じなら送れる。root は誰にでも
        let me = user(1000, 100);
        assert!(me.may_signal(Ids {
            uid: 1000,
            suid: 1000
        }));
        assert!(!me.may_signal(Ids { uid: 0, suid: 0 }));
        assert!(!me.may_signal(Ids {
            uid: 2000,
            suid: 2000
        }));
        // setuid のプログラム(実 1000、保存 0):動かした人は止められる
        assert!(me.may_signal(Ids { uid: 1000, suid: 0 }));
        assert!(Credentials::root().may_signal(Ids {
            uid: 2000,
            suid: 2000
        }));
        // 実効だけが合っていてもよい
        let mut c = user(3000, 100);
        c.euid = 2000;
        assert!(c.may_signal(Ids {
            uid: 2000,
            suid: 2000
        }));
    }
}
