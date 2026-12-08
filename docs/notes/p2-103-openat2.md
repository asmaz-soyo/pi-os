# フェーズ2-103 openat2:パスのたどり方を制限して開く

## なぜ必要か

uv は Python のアーカイブを展開するとき、1 回だけ `openat2`(437)を呼ぶ。`ENOSYS` なら `openat(…, O_PATH)` に戻る(qemu-user 8.2 も openat2 を持たず、同じように戻っていた)。動きはするが、`/proc/pios/unimplemented` に残る最後の 1 つだった。

アーカイブの展開は危ない。中のパスに `../../etc/passwd` や、外を指すシンボリックリンクがあると、展開先の外に書いてしまう。`openat2` の `RESOLVE_BENEATH` などを使うと、それをカーネルが止めてくれる。

## openat2 の形

```
openat2(dirfd, path, struct open_how *how, size)
struct open_how { u64 flags; u64 mode; u64 resolve; }
```

openat との違い:

- 引数を厳しく確かめる。openat は知らないフラグを黙って捨てるが、openat2 は `EINVAL`。作らないのに mode を渡すのも `EINVAL`
- 構造体は版ごとに後ろへ伸びる(`size` で伝える)。最初の版は 24 バイト。それより小さければ `EINVAL`。知らない後ろの部分は 0 でなければ `E2BIG`(新しいプログラムが、知らない機能を黙って無視されないように)
- `resolve` で、パスのたどり方を制限できる

| resolve | 意味 | 破ったら |
| --- | --- | --- |
| `RESOLVE_NO_XDEV` | マウントをまたがない | EXDEV |
| `RESOLVE_NO_MAGICLINKS` | マジックリンク(`/proc/<pid>/exe` など)を通らない | ELOOP |
| `RESOLVE_NO_SYMLINKS` | どのリンクも通らない | ELOOP |
| `RESOLVE_BENEATH` | dirfd の外に出ない(絶対パス、`..` で上へ、外を指すリンク) | EXDEV |
| `RESOLVE_IN_ROOT` | dirfd を `/` として扱う(`..` は根にとどまり、絶対パスのリンクも dirfd から) | — |
| `RESOLVE_CACHED` | キャッシュだけでたどる(作る・切り詰めるなら EAGAIN) | EAGAIN |

`BENEATH` と `IN_ROOT` の両方は `EINVAL`。範囲を決めた解決(BENEATH、IN_ROOT)では、マジックリンクは範囲の外へ飛べるので `EXDEV`。

## マジックリンク

`/proc/self/exe` は `ls -l` ではふつうのリンクに見える。しかし Linux では、文字列のパスをたどり直すのではなく、カーネルが持っている「開いたファイル」へ直接飛ぶ。そのため、名前が消えたファイルや、別の名前空間のファイルも指せる。これを**マジックリンク**と呼ぶ。Pi-OS は文字列をたどるが、区別できるように `File::is_magic_link` を足し、procfs のリンク(`ProcLink`)だけが true を返す。

## 作り:VFS のたどり方に規則を渡す

VFS のパスのたどり(`walk`)は、ルートから 1 要素ずつ進み、リンクがあれば中身を残りの要素の前に差し込む。これを `walk_from(根, パス, 最後を追うか, 規則)` にして、規則を見るようにした。

```
始め:cur = 根(dirfd のパス。リンクを含まない形にしてから)
絶対パス、または絶対パスのリンク:
  BENEATH → EXDEV    IN_ROOT → cur = 根    なし → cur = /
.. :cur が根なら  BENEATH → EXDEV   IN_ROOT → とどまる
リンク:NO_SYMLINKS → ELOOP
       マジックリンク:NO_MAGICLINKS → ELOOP、範囲を決めた解決 → EXDEV
進むたびに:NO_XDEV なら、cur のマウントが始めと同じか(違えば EXDEV)
```

- 根を「リンクを含まない形」にするのは、`..` で根に来たかを、文字列の比較で見分けるため
- 今までの `walk(パス)` は `walk_from("/", パス, 規則なし)` になった
- `openat2` は `Vfs::resolve_scoped` でたどった先のパスを、`openat` と共通にした `open_path` で開く。最後の要素は、`O_NOFOLLOW` か `O_CREAT | O_EXCL` のときは追わない

## 確かめたこと

- VFS のテスト:規則なしはいつもどおり、NO_SYMLINKS(途中のリンクもだめ、最後を追わないならよい)、BENEATH(絶対パス・`..`・外へのリンク・絶対パスのリンクは EXDEV、根へのリンクを通った dirfd でもよい)、IN_ROOT(`/x` も `../../x` も根の中)、NO_XDEV、NO_MAGICLINKS
- システムコールのテスト:規則なしで読み書き、大きな構造体、引数の誤り(EINVAL・E2BIG・EAGAIN)、dirfd からの BENEATH・IN_ROOT・NO_SYMLINKS・NO_XDEV、作るとき
- QEMU の結合テスト(両方の BSP、`/bin/openat2`):本物の `/proc/self/exe`(マジックリンク)、`/etc/resolv.conf`(リンク)、`/tmp` から外へ
- qemu-user は openat2 を持たないので、互換テストでは比べていない

## uv で試すと

`/proc/pios/unimplemented` が空になった。uv が呼ぶシステムコールは、また全部そろった。展開は、これまでどおり `/tmp` の大きさが足りずに止まる。
