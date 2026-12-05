//! コアごとのデータ。
//!
//! Pi 3B のコアは 4 つ(Cortex-A53)。コアの番号(0〜3)は、BSP が登録した関数で知る
//! (aarch64 では MPIDR_EL1 の Aff0)。コアごとに持つものは `PerCpu<T>` に入れ、
//! 今のコアの分を `get()` で取る。

use core::sync::atomic::{AtomicU32, Ordering};

/// コアの数の上限(Pi 3B は 4 つ)
pub const MAX_CPUS: usize = 4;

#[cfg(not(test))]
static CPU_ID: spin::Once<fn() -> usize> = spin::Once::new();

/// コアの番号を返す関数を登録する(BSP が起動のはじめに)
#[cfg(not(test))]
pub fn set_cpu_id(f: fn() -> usize) {
    CPU_ID.call_once(|| f);
}

/// 今動いているコアの番号(登録の前は 0:コア 0 だけが動いている)
#[cfg(not(test))]
pub fn cpu_id() -> usize {
    CPU_ID.get().map_or(0, |f| f())
}

#[cfg(test)]
std::thread_local! {
    // ホストのテストは並んで走るので、スレッドごとに「今のコア」を持つ
    static TEST_CPU: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// ホストのテストで、今のスレッドをコア `cpu` に見せる
#[cfg(test)]
pub fn set_test_cpu(cpu: usize) {
    TEST_CPU.with(|c| c.set(cpu));
}

#[cfg(test)]
pub fn cpu_id() -> usize {
    TEST_CPU.with(|c| c.get())
}

/// コアごとに 1 つずつ持つ `T`。ほかのコアの分も読めるので、`T` は `Sync`(アトミックな数など)
pub struct PerCpu<T> {
    slots: [T; MAX_CPUS],
}

impl<T> PerCpu<T> {
    pub const fn new(slots: [T; MAX_CPUS]) -> Self {
        Self { slots }
    }

    /// 今のコアの分
    pub fn get(&self) -> &T {
        &self.slots[cpu_id()]
    }

    /// コア `cpu` の分
    pub fn of(&self, cpu: usize) -> &T {
        &self.slots[cpu]
    }
}

/// 起きているコアの集まり(ビット)
pub struct Online(AtomicU32);

impl Online {
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    pub fn mark(&self, cpu: usize) {
        self.0.fetch_or(1 << cpu, Ordering::SeqCst);
    }

    pub fn is_online(&self, cpu: usize) -> bool {
        self.0.load(Ordering::SeqCst) & (1 << cpu) != 0
    }

    pub fn count(&self) -> u32 {
        self.0.load(Ordering::SeqCst).count_ones()
    }
}

impl Default for Online {
    fn default() -> Self {
        Self::new()
    }
}

/// カーネル全体の、起きているコア
pub static ONLINE: Online = Online::new();

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn each_cpu_sees_its_own_slot() {
        static COUNT: PerCpu<AtomicUsize> = PerCpu::new([const { AtomicUsize::new(0) }; MAX_CPUS]);
        set_test_cpu(2);
        COUNT.get().fetch_add(5, Ordering::Relaxed);
        set_test_cpu(0);
        COUNT.get().fetch_add(1, Ordering::Relaxed);
        assert_eq!(COUNT.of(2).load(Ordering::Relaxed), 5);
        assert_eq!(COUNT.of(0).load(Ordering::Relaxed), 1);
        assert_eq!(COUNT.of(1).load(Ordering::Relaxed), 0);
        assert_eq!(cpu_id(), 0);
    }

    #[test]
    fn online_cpus_are_counted() {
        let online = Online::new();
        online.mark(0);
        online.mark(3);
        online.mark(3);
        assert_eq!(online.count(), 2);
        assert!(online.is_online(3));
        assert!(!online.is_online(1));
    }
}
