# フェーズ2-124 mremap

## 何が起きていたか

Node.js(p2-125)を Pi-OS で動かすと、何も出さずに回り続けた。システムコールのトレースは:

```
mremap(0x7ffedf44b000, 0x1000, 0x2000) = -12 (ENOMEM)
mremap(0x7ffedf44a000, 0x1000, 0x2000) = -12 (ENOMEM)
…(1 ページずつ下へ、何十万回)
```

呼んでいたのは musl の `pthread_getattr_np`(main のスレッドのスタックの大きさを知る)。スタックの下のページに `mremap(addr, 1 ページ, 2 ページ, 0)` を呼び、ENOMEM(そのページはあるが伸ばせない)なら 1 ページ下へ、EFAULT(そのページはない)ならそこがスタックの終わり。Pi-OS の `mremap` は、いつも ENOMEM を返していた(「libc は ENOMEM なら写して代わりにする」という前提)ので、終わらなかった。

## Linux の mremap

`mremap(old, old_size, new_size, flags)`:

- 古い範囲にマップされていないページがあれば EFAULT
- 縮める:後ろを外して、同じアドレス
- 伸ばす:後ろが空いていれば、その場で(同じ権限)。空いていなければ、`MREMAP_MAYMOVE` があれば新しい場所に動かして中身を持っていく、なければ ENOMEM
- 知らないフラグ、ページの境目でないアドレス、大きさ 0 は EINVAL

Pi-OS もこうした。伸ばした所は「触ったら用意する」範囲にする(p2-121)。動かすときは、触ったページだけ中身を写す。`MREMAP_FIXED`(決めた場所へ)と `MREMAP_DONTUNMAP` は、まだない(EINVAL)。

## つまずき:伸ばした所を、次の mmap が渡した

`mremap` を作ると、uv の結合テストで Python が musl の割り当て器(mallocng)の assert で落ちた。mallocng は、大きな領域の `realloc` で `mremap(MREMAP_MAYMOVE)` を使う。`realloc` を繰り返すテストを作ってトレースすると:

```
mremap(0x40000003b000, 0x33000, 0x65000) = 0x40000003b000   ← その場で 0x3b000..0xa0000 に
…
mmap(…, 0x1f000, …) = 0x40000006f000                       ← その中を渡した!
```

カーネルが選ぶ `mmap` の場所は「次の場所」(`mmap_next`)から順に取っていた。`mremap` がその場で伸ばして、`mmap_next` より後ろまで使ったのに、`mmap_next` を進めていなかった。

- その場で伸ばしたら、`mmap_next` を伸ばした所の後ろまで進める
- `mmap` と `mremap` で動かす先は、使っている所(MAP_FIXED で置いた所なども)を飛ばして選ぶ

## 確かめたこと

- ホストのテスト:MAYMOVE で動かすと中身がついてくる、動かしたあとの古い場所は EFAULT、知らないフラグは EINVAL
- 互換テスト `mremap`:その場で伸ばす・縮める、ふさがっていれば ENOMEM、MAYMOVE で動かす、マップされていない所は EFAULT、境目でない・知らないフラグは EINVAL、`pthread_getattr_np` がすぐに main のスタックの大きさを返す。Linux と同じ結果
- 互換テスト `realloc`:ほかの割り当てと混ぜて、大きな `realloc` を 40 回伸ばし縮めしても中身が残る(直す前は Pi-OS で 139)
- 両方の BSP の結合テスト(uv と Python を含む)、スナップショット
