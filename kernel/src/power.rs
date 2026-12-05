//! 電源:reboot(2) の止め方(停止、電源断、再起動)。
//!
//! どうやって止めるかはボードが決める(QEMU ならセミホスティングで終わる、PSCI で再起動する、
//! 実機ならウォッチドッグ)。コアは引数を読み解き、ファイルシステムを書き出してから、
//! 起動時に boot が登録した関数に渡すだけ。

use crate::Errno;
use crate::sync::SpinLock;

/// 止め方
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// CPU を止める(LINUX_REBOOT_CMD_HALT)
    Halt,
    /// 電源を切る(LINUX_REBOOT_CMD_POWER_OFF)
    PowerOff,
    /// 再起動する(LINUX_REBOOT_CMD_RESTART)
    Restart,
}

/// reboot(2) の 1 つ目のマジックナンバー
const MAGIC1: u32 = 0xfee1_dead;
/// 2 つ目はこのどれか(Linus Torvalds と娘たちの誕生日)
const MAGIC2: [u32; 4] = [672274793, 85072278, 369367448, 537993216];

const CMD_RESTART: u32 = 0x0123_4567;
const CMD_HALT: u32 = 0xcdef_0123;
const CMD_POWER_OFF: u32 = 0x4321_fedc;
const CMD_RESTART2: u32 = 0xa1b2_c3d4;
const CMD_CAD_ON: u32 = 0x89ab_cdef;
const CMD_CAD_OFF: u32 = 0;

/// reboot(2) の引数を読み解く。止めるなら Some、何もしないコマンド(Ctrl-Alt-Del の設定)なら None。
/// マジックが違う、知らないコマンドは EINVAL
pub fn decode(magic1: u32, magic2: u32, cmd: u32) -> Result<Option<Action>, Errno> {
    if magic1 != MAGIC1 || !MAGIC2.contains(&magic2) {
        return Err(Errno::EINVAL);
    }
    match cmd {
        CMD_HALT => Ok(Some(Action::Halt)),
        CMD_POWER_OFF => Ok(Some(Action::PowerOff)),
        CMD_RESTART | CMD_RESTART2 => Ok(Some(Action::Restart)),
        CMD_CAD_ON | CMD_CAD_OFF => Ok(None),
        _ => Err(Errno::EINVAL),
    }
}

/// 止める関数(boot が起動時に登録する)
pub type Handler = fn(Action) -> !;

static HANDLER: SpinLock<Option<Handler>> = SpinLock::new(None);

/// 止める関数を登録する
pub fn set_handler(f: Handler) {
    *HANDLER.lock() = Some(f);
}

/// 止める。登録した関数がなければ(ホストのテストなど)EINVAL を返す
pub fn perform(action: Action) -> Result<core::convert::Infallible, Errno> {
    let handler = (*HANDLER.lock()).ok_or(Errno::EINVAL)?;
    crate::println!("reboot: {action:?}");
    handler(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAGIC1: u32 = 0xfee1_dead;
    const MAGIC2: u32 = 672274793; // 0x28121969(Linus の娘の誕生日)

    #[test]
    fn reboot_commands_need_the_magic_numbers() {
        assert_eq!(
            decode(MAGIC1, MAGIC2, 0x4321_fedc),
            Ok(Some(Action::PowerOff))
        );
        assert_eq!(
            decode(MAGIC1, MAGIC2, 0x0123_4567),
            Ok(Some(Action::Restart))
        );
        assert_eq!(decode(MAGIC1, MAGIC2, 0xcdef_0123), Ok(Some(Action::Halt)));
        // 2 つ目のマジックは 4 つのどれでもよい
        assert_eq!(
            decode(MAGIC1, 85072278, 0x0123_4567),
            Ok(Some(Action::Restart))
        );
        // Ctrl-Alt-Del の扱いを決めるだけのもの:何もしない
        assert_eq!(decode(MAGIC1, MAGIC2, 0x89ab_cdef), Ok(None));
        assert_eq!(decode(MAGIC1, MAGIC2, 0), Ok(None));
        // マジックが違う、知らないコマンド
        assert_eq!(decode(0x1234, MAGIC2, 0x4321_fedc), Err(Errno::EINVAL));
        assert_eq!(decode(MAGIC1, 1, 0x4321_fedc), Err(Errno::EINVAL));
        assert_eq!(decode(MAGIC1, MAGIC2, 0x5555), Err(Errno::EINVAL));
    }
}
