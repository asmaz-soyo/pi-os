# フェーズ3-17 デバイスツリーを読む

これまで BSP は、デバイスのアドレスを決め打ちにしていた(virt の PL011 は 0x0900_0000、virtio-mmio は 0x0a00_0000 から 0x200 ずつ 32 個、RAM は 128MiB …)。けれども、QEMU の `-m` を変えれば RAM の大きさは変わる。実機でも、ファームウェアの版で変わることがある。

本物の OS は、ブートローダから **デバイスツリー**(DTB)を受け取り、そこに書いてあるデバイスを探す。このステップでは、まず DTB を読む部品(`drivers/devicetree`)を作る。

## デバイスツリーとは

「このボードには、どのデバイスが、どのアドレスと割り込みで付いているか」を書いた木。人が書くときはテキスト(DTS)で、

```dts
/ {
    #address-cells = <2>;
    #size-cells = <2>;
    memory@40000000 {
        device_type = "memory";
        reg = <0x0 0x40000000 0x0 0x8000000>;   // アドレス 0x4000_0000、大きさ 128MiB
    };
    pl011@9000000 {
        compatible = "arm,pl011", "arm,primecell";
        reg = <0x0 0x9000000 0x0 0x1000>;
        interrupts = <0 1 4>;                    // SPI 1、レベル
    };
    chosen { stdout-path = "/pl011@9000000"; };
};
```

これを `dtc` で、カーネルが読みやすいバイナリ(DTB、FDT)にする。QEMU の virt は、自分で DTB を作って RAM に置く(`-M virt,dumpdtb=virt.dtb` で取り出せる。1MiB に詰め物がしてある)。

## バイナリの形

```text
ヘッダ(40 バイト、ビッグエンディアン)
  magic 0xd00dfeed / totalsize / 構造ブロックの位置 / 文字列ブロックの位置 / …
構造ブロック:32 ビットのトークンの列
  BEGIN_NODE(1) "pl011@9000000\0" 詰め物
    PROP(3) 値の長さ 名前の位置 値 詰め物
    PROP(3) …
    BEGIN_NODE(1) … (子)
    END_NODE(2)
  END_NODE(2)
  END(9)
文字列ブロック:"compatible\0reg\0interrupts\0…"
```

プロパティの名前は、文字列ブロックへの位置(オフセット)で持つ。同じ名前(`reg`、`compatible`)が何百回も出てくるので、1 回だけ書けば済む。

## `reg` の読み方

`reg` は「アドレスと大きさの組」の並びだが、それぞれが 32 ビットの数いくつでできているかは、**親** のノードの `#address-cells` と `#size-cells` で決まる。virt の根は 2 と 2(64 ビットのアドレスと大きさ)、Pi の `soc` の下は 1 と 1。そこで、木をたどりながら、深さごとに「子の reg の読み方」を覚えておく(`Nodes::cells`)。

## 作ったもの(`drivers/devicetree`)

- `Fdt::new(&[u8])`、`Fdt::from_ptr(x0)`(起動時は場所しか分からないので、大きさはヘッダから)
- `nodes()`:深さ優先ですべてのノード
- `find_path("/soc/gpio@3f200000")`(`@` から後ろは省いてもよい)
- `compatible("virtio,mmio")`:ドライバを探す決まった方法
- `Node::property` / `property_str` / `cells` / `compatible` / `reg`
- `memory()`:RAM の範囲

ヒープを使わない(RAM の大きさを知るために、ヒープを作る前に読みたい)。深さは 16 段まで。

計画書では `fdt` クレートを使うことにしていたが、形式が単純で、中身を追えることが目的なので自分で書いた(ADR-0013)。

## 確かめたこと

- ホストのテスト:テストの中で小さな DTB を組み立てる(`Builder`。`dtc` の代わり)。ヘッダの確かめ、ノードの順番とパス、文字列と数のプロパティ、親の cells で読む `reg`、`compatible` で探す、RAM の範囲
- QEMU が作った本物の virt の DTB も読めることを、一度だけ手で確かめた(RAM 128MiB、PL011、GIC、virtio-mmio 32 個と割り込み 16〜、ノード 62 個)

次のステップで、起動時に x0 の DTB を読み、決め打ちのアドレスの代わりに使う。
