# フェーズ2-119 /proc/self は、プロセスの番号を指すシンボリックリンク

## 何が違っていたか

Pi-OS の `/proc/self` は、ディレクトリの別名として、今の**スレッド**の番号に置き換えていた。

- `readlink("/proc/self")` が EINVAL(リンクでない)
- スレッドから `/proc/self/…` を見ると、スレッドの番号のディレクトリを見ていた

Linux では:

| パス | 何か | 指す先 |
| --- | --- | --- |
| `/proc/self` | シンボリックリンク | 呼んだ**プロセス**(スレッドのグループ)の番号(`1234`) |
| `/proc/thread-self` | シンボリックリンク | 呼んだスレッド(Linux では `1234/task/1240`) |

libuv や Node.js は `readlink("/proc/self")` で自分のプロセスの番号を知ったり、スレッドから `/proc/self/…` を読んだりする。

## 直し方

- procfs の `lookup("/self")` は、プロセスの番号(`group_of(今のスレッド)`)を指すリンクを返す。VFS がたどって `/proc/1234` になる。`/thread-self` は今のスレッドの番号を指す(Pi-OS には `/proc/<pid>/task` がまだないので、スレッドの番号のディレクトリ)
- これらは普通のリンク。`/proc/<pid>/exe`(マジックリンク、p2-103)と見分けるため、`ProcLink` に `magic` の印を足した
- procfs の名前はプロセスごとに変わるので、VFS の dentry キャッシュには覚えない(前からそう)

## 確かめたこと

- 互換テスト `procself`:main からもスレッドからも、`readlink("/proc/self")` は getpid、`/proc/self/exe` がある、lstat はリンク。Linux と同じ結果。直す前の Pi-OS は、readlink が失敗し、lstat はディレクトリだった
- 両方の BSP の結合テスト(`/proc/self/exe` の結合テストを含む)、スナップショット
