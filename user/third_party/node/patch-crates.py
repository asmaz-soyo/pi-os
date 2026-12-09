# crates.gyp をクロスビルド向けに直す:ターゲット側(_toolset=="target")だけ aarch64-unknown-linux-musl で
# cargo を動かし、そのライブラリをリンクする。ホスト側(mksnapshot など)は今までどおり
import sys
p = sys.argv[1]
s = open(p).read()
if "PIOS_CROSS" in s:
    sys.exit(0)
T = "aarch64-unknown-linux-musl"
lib = "<(SHARED_INTERMEDIATE_DIR)/%s/release/libnode_crates.a" % T
start = s.index("      'target_name': 'node_crates',\n")
anchor = "\n      'conditions': [\n"
at = s.index(anchor, start) + len(anchor)
add = """        # PIOS_CROSS
        ['_toolset=="target"', {
          'link_settings': {
            'libraries!': ['<(node_crates_libpath)'],
            'libraries': ['%s'],
          },
          'actions': [{
            'action_name': 'cargo_build_cross',
            'inputs': ['Cargo.toml', 'Cargo.lock', 'src/lib.rs'],
            'outputs': ['%s'],
            'action': ['<(cargo)', 'rustc', '--release', '--target', '%s', '--frozen',
                       '--target-dir', '<(SHARED_INTERMEDIATE_DIR)'],
          }],
        }],
""" % (lib, lib, T)
s = s[:at] + add + s[at:]
open(p, "w").write(s)
