//! ブロックデバイス(ディスク)のポート。

/// ブロック(セクタ)の大きさ
pub const BLOCK_SIZE: usize = 512;

/// 512 バイト単位で読み書きできるデバイス。
pub trait BlockDevice: Send {
    /// ブロックの数
    fn block_count(&self) -> u64;
    /// ブロック `lba` を `buf`(512 バイト)に読む
    fn read_block(&mut self, lba: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), BlockError>;
    /// `buf` をブロック `lba` に書く
    fn write_block(&mut self, lba: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), BlockError>;
    /// `lba` から続いたブロックを読む(`buf` の長さは BLOCK_SIZE の倍数)。デバイスへの要求は重いので、
    /// まとめて 1 回で読めるデバイスは、これを自分で作る。既定は 1 ブロックずつ
    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        for (i, block) in buf.as_chunks_mut::<BLOCK_SIZE>().0.iter_mut().enumerate() {
            self.read_block(lba + i as u64, block)?;
        }
        Ok(())
    }
    /// `lba` から続いたブロックに書く(`buf` の長さは BLOCK_SIZE の倍数)。既定は 1 ブロックずつ
    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        for (i, block) in buf.as_chunks::<BLOCK_SIZE>().0.iter().enumerate() {
            self.write_block(lba + i as u64, block)?;
        }
        Ok(())
    }
    /// まだディスクに書いていないもの(キャッシュの中など)を書く
    fn flush(&mut self) -> Result<(), BlockError> {
        Ok(())
    }
    /// まだ書いていないもののうち、`age_ns` ナノ秒より前から書いていないものだけを書く
    /// (後ろで少しずつ書き出すため)
    fn flush_older(&mut self, _age_ns: u64) -> Result<(), BlockError> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    /// 範囲の外
    OutOfRange,
    /// デバイスが失敗を返した
    Io,
}
