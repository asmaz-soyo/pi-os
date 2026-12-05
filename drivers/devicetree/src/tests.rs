extern crate std;
use super::*;
use std::string::String;
use std::vec::Vec;

/// テスト用に、小さな DTB を組み立てる(dtc の代わり)
#[derive(Default)]
struct Builder {
    structs: Vec<u8>,
    strings: Vec<u8>,
}

impl Builder {
    fn word(&mut self, w: u32) {
        self.structs.extend(w.to_be_bytes());
    }

    fn align(&mut self) {
        while self.structs.len() % 4 != 0 {
            self.structs.push(0);
        }
    }

    fn begin(&mut self, name: &str) -> &mut Self {
        self.word(1);
        self.structs.extend(name.as_bytes());
        self.structs.push(0);
        self.align();
        self
    }

    fn end(&mut self) -> &mut Self {
        self.word(2);
        self
    }

    fn prop(&mut self, name: &str, value: &[u8]) -> &mut Self {
        let off = match find(&self.strings, name) {
            Some(o) => o,
            None => {
                let o = self.strings.len();
                self.strings.extend(name.as_bytes());
                self.strings.push(0);
                o
            }
        };
        self.word(3);
        self.word(value.len() as u32);
        self.word(off as u32);
        self.structs.extend(value);
        self.align();
        self
    }

    fn cells(&mut self, name: &str, cells: &[u32]) -> &mut Self {
        let v: Vec<u8> = cells.iter().flat_map(|c| c.to_be_bytes()).collect();
        self.prop(name, &v)
    }

    fn str(&mut self, name: &str, s: &str) -> &mut Self {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        self.prop(name, &v)
    }

    fn nop(&mut self) -> &mut Self {
        self.word(4);
        self
    }

    fn build(&mut self) -> Vec<u8> {
        self.word(9);
        // ヘッダ(40 バイト)、メモリ予約表(空:0 の組 1 つ)、構造、文字列
        let rsv = 40;
        let structs = rsv + 16;
        let strings = structs + self.structs.len();
        let total = strings + self.strings.len();
        let mut out = Vec::new();
        for w in [
            0xd00d_feed,
            total as u32,
            structs as u32,
            strings as u32,
            rsv as u32,
            17,
            16,
            0,
            self.strings.len() as u32,
            self.structs.len() as u32,
        ] {
            out.extend(u32::to_be_bytes(w));
        }
        out.extend([0u8; 16]);
        out.extend(&self.structs);
        out.extend(&self.strings);
        out
    }
}

fn find(hay: &[u8], name: &str) -> Option<usize> {
    let mut at = 0;
    for s in hay.split(|&b| b == 0) {
        if s == name.as_bytes() {
            return Some(at);
        }
        at += s.len() + 1;
    }
    None
}

/// QEMU の virt に似た木
fn virt_like() -> Vec<u8> {
    let mut b = Builder::default();
    b.begin("")
        .cells("#address-cells", &[2])
        .cells("#size-cells", &[2])
        .str("compatible", "linux,dummy-virt")
        .begin("memory@40000000")
        .str("device_type", "memory")
        .cells("reg", &[0, 0x4000_0000, 0, 0x0800_0000])
        .end()
        .begin("chosen")
        .str("stdout-path", "/pl011@9000000")
        .end()
        .nop()
        .begin("pl011@9000000")
        .prop("compatible", b"arm,pl011\0arm,primecell\0")
        .cells("reg", &[0, 0x0900_0000, 0, 0x1000])
        .cells("interrupts", &[0, 1, 4])
        .end();
    for (i, addr) in [0x0a00_0200u32, 0x0a00_0000].iter().enumerate() {
        b.begin(&std::format!("virtio_mmio@{addr:x}"))
            .str("compatible", "virtio,mmio")
            .cells("reg", &[0, *addr, 0, 0x200])
            .cells("interrupts", &[0, 17 - i as u32, 1])
            .end();
    }
    b.begin("soc")
        .cells("#address-cells", &[1])
        .cells("#size-cells", &[1])
        .begin("gpio@3f200000")
        .str("compatible", "brcm,bcm2835-gpio")
        .cells("reg", &[0x3f20_0000, 0xb4])
        .end()
        .end();
    b.end().build()
}

#[test]
fn the_header_is_checked() {
    let dtb = virt_like();
    assert!(Fdt::new(&dtb).is_ok());
    let mut bad = dtb.clone();
    bad[0] = 0;
    assert_eq!(Fdt::new(&bad).err(), Some(Error::BadMagic));
    assert_eq!(Fdt::new(&dtb[..20]).err(), Some(Error::Truncated));
    // ヘッダの大きさより短い
    assert_eq!(
        Fdt::new(&dtb[..dtb.len() - 1]).err(),
        Some(Error::Truncated)
    );
}

#[test]
fn the_size_is_read_from_the_header_when_only_a_pointer_is_known() {
    // 起動したときに分かるのは場所(x0)だけ。大きさはヘッダの totalsize から
    let dtb = virt_like();
    let fdt = unsafe { Fdt::from_ptr(dtb.as_ptr()) }.unwrap();
    assert_eq!(fdt.size(), dtb.len());
}

#[test]
fn nodes_are_visited_in_order_with_their_paths() {
    let dtb = virt_like();
    let fdt = Fdt::new(&dtb).unwrap();
    let names: Vec<String> = fdt.nodes().map(|n| String::from(n.name())).collect();
    assert_eq!(
        names,
        [
            "",
            "memory@40000000",
            "chosen",
            "pl011@9000000",
            "virtio_mmio@a000200",
            "virtio_mmio@a000000",
            "soc",
            "gpio@3f200000"
        ]
    );
    assert_eq!(
        fdt.find_path("/soc/gpio@3f200000").unwrap().name(),
        "gpio@3f200000"
    );
    assert_eq!(fdt.find_path("/chosen").unwrap().name(), "chosen");
    assert!(fdt.find_path("/nothing").is_none());
}

#[test]
fn properties_are_read_as_strings_and_cells() {
    let dtb = virt_like();
    let fdt = Fdt::new(&dtb).unwrap();
    let chosen = fdt.find_path("/chosen").unwrap();
    assert_eq!(chosen.property_str("stdout-path"), Some("/pl011@9000000"));
    let uart = fdt.find_path("/pl011@9000000").unwrap();
    // compatible は NUL で区切った文字列の並び
    let compat: Vec<&str> = uart.compatible().collect();
    assert_eq!(compat, ["arm,pl011", "arm,primecell"]);
    assert!(uart.is_compatible("arm,primecell"));
    assert_eq!(
        uart.cells("interrupts").unwrap().collect::<Vec<_>>(),
        [0, 1, 4]
    );
    assert!(uart.property("nothing").is_none());
}

#[test]
fn reg_uses_the_cell_sizes_of_the_parent() {
    // ルートは #address-cells = 2、#size-cells = 2。soc の下は 1 と 1
    let dtb = virt_like();
    let fdt = Fdt::new(&dtb).unwrap();
    let mem = fdt.find_path("/memory@40000000").unwrap();
    assert_eq!(mem.reg().collect::<Vec<_>>(), [(0x4000_0000, 0x0800_0000)]);
    let gpio = fdt.find_path("/soc/gpio@3f200000").unwrap();
    assert_eq!(gpio.reg().collect::<Vec<_>>(), [(0x3f20_0000, 0xb4)]);
}

#[test]
fn devices_are_found_by_compatible() {
    let dtb = virt_like();
    let fdt = Fdt::new(&dtb).unwrap();
    let virtio: Vec<u64> = fdt
        .compatible("virtio,mmio")
        .map(|n| n.reg().next().unwrap().0)
        .collect();
    assert_eq!(virtio, [0x0a00_0200, 0x0a00_0000]);
    // memory の大きさ(device_type = "memory")
    assert_eq!(
        fdt.memory().collect::<Vec<_>>(),
        [(0x4000_0000, 0x0800_0000)]
    );
}
