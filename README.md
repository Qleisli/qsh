# qsh

`qsh` は、UNIX 風のパイプで量子プログラムを組み立てるバッチ実行器です。Rust の実行器と Qleisli の qrate を同じリポジトリで管理します。

## 実行

Rust 1.85 以降と [Qleisli 0.3.1 のネイティブチェッカー](https://github.com/MGYamada/Qleisli/releases/tag/v0.3.1)を用意します。`qsh` は Qleisli 0.3.1 ライブラリを組み込み、`QLEISLI_KERNEL` でチェッカーを選びます。`QLEISLI` は比較テストで参照用 CLI のパスを指定する設定です。

```sh
export QLEISLI_KERNEL=/absolute/path/to/bin/qleisli-kernel
cargo build --locked
./target/debug/qsh examples/qft.qsh
```

`examples/qft.qsh` の内容です。

```sh
qprepare 2 | qft | qmeasure | qrun
```

`qrun` は `qleisli run` と同じ形式で確率分布を標準出力に返します。

```text
00: 2.500000000000e-1
01: 2.500000000000e-1
10: 2.500000000000e-1
11: 2.500000000000e-1
```

1行に1つのパイプラインを書きます。空行と `#` 以降はコメントとして読み飛ばせます。先頭の `qprepare N` が `N` 量子ビットをゼロ初期化する命令を IR に記録します。`qft` は省略・反復でき、最後は `qmeasure | qrun` です。`qmeasure` は全ビットの Z 基底測定を指定します。

対応幅は `qft` を含むパイプラインでは **1〜3 量子ビット**、ゼロ初期化と測定だけでは **1〜11 量子ビット**です。Qleisli 0.3.1 の通常の `run` で確認した範囲です。4 量子ビット以上の標準 QFT はこの実行経路で扱える位相の範囲を超え、12 量子ビット以上の初期化と測定はこの qrate のソース展開上限に達します。

ファイルの最後まで構文・引数・接続を検査し、全回路をネイティブチェッカーで検証してから、各パイプラインを順に実行します。`qrun` は検証時に受理された回路を実行します。事前検証でエラーがあれば、確率分布を出力する前にファイル名・行・列と原因を標準エラーに出して終了します。実行中にエラーが発生した場合は、その行で停止します。

## モジュールの呼び出し

バッチと同じディレクトリの `Qsh.toml` にモジュールと公開関数を登録すると、`module::function` をパイプの一段に書けます。qsh は全行をリンクしてネイティブ検証を終えてから実行します。

```sh
./target/debug/qsh examples/phase3/qft.qsh
```

この例は `qprepare 2 | fourier::forward | qmeasure | qrun` を実行します。[モジュール登録の例](examples/phase3/Qsh.toml) · [ABI の呼び出し規約](docs/phase3-abi.md)

## 開発と検証

[`Qlirgo.toml`](Qlirgo.toml) は `../example` と同じスキーマ 2、エディション 2026 を使います。qrate の検証には [qlirgo 0.3.1](https://github.com/MGYamada/qlirgo/releases/tag/v0.3.1) が必要です。

```sh
cargo test --locked
cargo test --locked -- --ignored
qlirgo fmt --check
qlirgo check
qlirgo lint --lint-config lint.json --deny-warnings --deny-unmatched-scopes
qlirgo build
qlirgo doc --test
```

`--ignored` を指定したテストでは、ネイティブチェッカーを使ってバッチ全体の事前検証と対応幅の上限を確かめ、出力を Qleisli CLI 0.3.1 の `qleisli run` と比較します。qrate の関数と実行可能な例は [qrate ガイド](docs/README.md) にあります。

`cli/batch.rs` はバッチを解析し、`cli/abi.rs` が名前解決と ABI 検証を、`cli/ir.rs` が型付き IR の接続検証を担当します。この中核はホスト I/O から独立しています。`cli/modules.rs` がマニフェストとモジュールを読み込み、`cli/qleisli.rs` が静的リンク・ネイティブ検証・実行を担当します。将来は `qsh` 固有のコードをすべて `.qli` に移し、入出力を汎用ランタイムに委ねる方針です。

型規則と検証手順は [Phase 2 の型付き・検証済み量子 IR 設計](docs/phase2-ir.md) にまとめています。
