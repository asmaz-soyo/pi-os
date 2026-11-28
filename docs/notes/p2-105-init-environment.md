# フェーズ2-105 init が渡す環境変数(PATH、HOME、TERM)

## 何が起きていたか

`uv python find` が、ときどき PATH のディレクトリを 1 つも調べずに「見つからない」と言った。システムコールのトレースを取ると、`Searching PATH for executables` のあと、ディレクトリを調べるシステムコール(`newfstatat`)が 1 つも出ていなかった。

`env` で見ると、シェルの子の環境に PATH がない:

```
# env
SHLVL=1
HOME=/tmp/home
OLDPWD=/
PWD=/tmp
```

BusyBox の ash は、環境に PATH がないと、自分の中だけで既定の PATH(`/sbin:/usr/sbin:/bin:/usr/bin`)を使う。コマンドは探せるが、その PATH を子の環境には入れない。uv は自分の環境の PATH から Python を探すので、何も探せなかった。`PATH=/usr/bin uv …` と書いたときだけ子に PATH が渡るので、成功したり失敗したりして見えた。

## Linux ではどうなっているか

- カーネルは最初のプログラム(init)を、`HOME=/` と `TERM=linux` の環境で動かす(`init/main.c` の `envp_init`)
- init が PATH を足す。BusyBox の init は `PATH=/sbin:/usr/sbin:/bin:/usr/bin`、systemd も同じような既定値を持つ
- ほかのプログラムは、execve で環境を受け継ぐ

Pi-OS では、カーネル(boot)が init の役目もして、`/etc/init.rc` のプログラムを順に動かす。そのときの環境が空だった(`load_with_interp(…, argv, &[], …)`)。

## 直し方

boot が動かすプログラムに、Linux のカーネルと BusyBox の init を合わせた環境を渡す。

```rust
const INIT_ENV: &[&[u8]] = &[
    b"HOME=/",
    b"TERM=linux",
    b"PATH=/sbin:/usr/sbin:/bin:/usr/bin",
];
```

## 確かめたこと

- QEMU の結合テスト(両方の BSP):プログラムの環境に、PATH・HOME・TERM がこの値である。直す前は 3 つともなかった
- スナップショット
