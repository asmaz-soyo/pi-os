#!/bin/sh
# Node.js を aarch64-linux-musl 向けにクロスビルドし、target/node/node に置く(README.md の手順を 1 本にしたもの)。
#   user/third_party/node/build.sh            ICU つき(Intl、toLocaleString が使える)
#   INTL=none user/third_party/node/build.sh  ICU なし(前の版。ビルドが速く、小さい)
# 8 コアの PC で数時間かかる。JOBS でジョブの数を変えられる(既定 6。メモリが少なければ減らす)
set -eu
VERSION=v26.13.1
SHA256=a7f6204ff63b6a2cd274d48903285abb86ed53a99070e532d4c2fd787457d9e6
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
WORK=$ROOT/target/node-build
JOBS=${JOBS:-6}
mkdir -p "$WORK"
cd "$WORK"

TARBALL=node-$VERSION.tar.xz
if [ ! -f "$TARBALL" ]; then
    curl -fsSL -o "$TARBALL.part" "https://nodejs.org/dist/$VERSION/$TARBALL"
    mv "$TARBALL.part" "$TARBALL"
fi
echo "$SHA256  $TARBALL" | sha256sum -c -
[ -d node-$VERSION ] || tar xf "$TARBALL"

# zig の包み。configure は OpenSSL のヘッダを標準入力(-)で前処理して版を調べるが、zig は言語の
# 指定のない標準入力をホストの /usr/include で前処理してしまう。- のときは -x c を付ける
mkdir -p bin
for tool in cc c++; do
    cat > bin/zig-$tool <<EOF
#!/bin/sh
for a in "\$@"; do
    if [ "\$a" = "-" ]; then exec zig $tool -target aarch64-linux-musl -x c "\$@"; fi
done
exec zig $tool -target aarch64-linux-musl "\$@"
EOF
    chmod +x bin/zig-$tool
done
printf '#!/bin/sh\nexec zig ar "$@"\n' > bin/zig-ar
chmod +x bin/zig-ar

INTL_FLAGS=--with-intl=full-icu
[ "${INTL:-full}" = none ] && INTL_FLAGS=--without-intl

cd node-$VERSION
# target/ の下はこのリポジトリのワークスペースの中なので、Node の中の Rust のクレート(deps/crates)を
# cargo が Pi-OS のワークスペースの一部だと思って止まる。空の [workspace] で独立させる
grep -q '^\[workspace\]' deps/crates/Cargo.toml || printf '\n[workspace]\n' >> deps/crates/Cargo.toml
# ICU つきでは Temporal のために Rust のクレート(deps/crates)をリンクする。Node の gyp はクロスビルドでも
# ホスト向けにしか cargo を動かさないので、ターゲット側は aarch64-unknown-linux-musl で作るように直す
python3 "$ROOT/user/third_party/node/patch-crates.py" deps/crates/crates.gyp
export CC=$WORK/bin/zig-cc CXX=$WORK/bin/zig-c++ AR=$WORK/bin/zig-ar
export CC_host=gcc CXX_host=g++ AR_host=ar
./configure --dest-cpu=arm64 --dest-os=linux --cross-compiling --fully-static \
    $INTL_FLAGS --without-node-snapshot --without-node-code-cache --without-inspector
make -j"$JOBS"
mkdir -p "$ROOT/target/node"
# デバッグ情報つきだと 1.2GB ある。aarch64 の ELF が読める llvm-strip(Rust のツールチェーンにある)で落とす
STRIP=$(ls "$HOME"/.rustup/toolchains/*/lib/rustlib/*/bin/llvm-strip | head -1)
"$STRIP" -o "$ROOT/target/node/node" out/Release/node
echo "built $ROOT/target/node/node ($INTL_FLAGS)"
