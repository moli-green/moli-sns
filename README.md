# Moli SNS (Veilid + JXL Prototype)

[veilid_jxl_spec.md](./veilid_jxl_spec.md) に基づく、Veilid（DHT / Private Route）と JPEG XL（`cjxl` + `jxl-oxide` プログレッシブ描画）を使った分散 SNS プロトタイプです。

## 前提条件
- Rust / Cargo
- `cjxl` コマンド（`libjxl`）が PATH 上に存在すること

## 2ノードでの起動例

### ターミナル1 (Alice)
```bash
cargo run -- --name Alice --port 3001 --data-dir ./data/alice
```
ブラウザで http://127.0.0.1:3001 を開きます。

### ターミナル2 (Bob)
```bash
cargo run -- --name Bob --port 3002 --data-dir ./data/bob
```
ブラウザで http://127.0.0.1:3002 を開きます。

## 動作確認手順
1. 両ノードのヘッダーが `AttachedGood` / `AttachedStrong` `(Ready)` および `PrivateRoute: Ready` になるのを待ちます。
2. Alice 側でイラストを添付して「Veilid に投稿」をクリックします。
3. Alice の投稿カードの `Key Copy`（Post DHT Key）またはヘッダーの `Timeline Key` をコピーします。
4. Bob 側の「他のノードから取得」フォームに貼り付けて「投稿取得」または「TL取得」をクリックします。
5. `thumb`（512px）が即座に表示された後、`main`（1600px）がプログレッシブに更新・完了します。
