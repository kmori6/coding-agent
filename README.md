# daiku

ローカルコードの探索、編集、テストを支援する Rust CLI です。

## Install

```sh
cargo install --locked --path .
```

## Usage

作業対象のディレクトリで `OPENAI_API_KEY` を設定し、Daiku を実行します。

```sh
export OPENAI_API_KEY="your-api-key"
daiku
daiku "このリポジトリを要約して"
```

プロジェクトに `.env.sample` を `.env` としてコピーし、そこで `OPENAI_API_KEY` を設定することもできます。Daiku は作業ディレクトリからこの環境変数を読み込みます。

## Architecture

```mermaid
flowchart TB
    User["ユーザー"]
    LLM["LLM"]

    subgraph Daiku["daiku CLI"]
        direction TB
        Agent["エージェントループ"]
        Agent --- Context["コンテキスト管理"]
        Agent --- Execution["実行制御"]
        Agent --- Sessions["セッション管理"]

        Context --- Prompts["プロンプト"]
        Execution --- Tools["ツール"]
    end

    User <--> Daiku
    LLM <--> Daiku
```

## Agent Loop

```mermaid
flowchart TD
    A[新規ユーザー入力] --> B[メッセージを履歴に追加]

    subgraph AgentLoop[Agent Loop]
        B --> C[コンテキスト構築]
        C --> D[LLM推論]
        D --> E{ツール呼び出しあり？}
        E -->|はい| F[ツール実行]
        F --> G[ツール結果の履歴追加]
        G --> C
        E -->|いいえ| H[最終応答]
    end

    H --> I[待機]
```

## Tools

- `read`：テキストファイルの指定行範囲を読み取り
- `write`：新しいテキストファイルを作成
- `edit`：既存ファイル内の完全一致箇所を置換
- `shell`：作業ディレクトリでコマンドを実行
- `web_search`：OpenAI 経由でウェブページを検索・取得

## LLMs

Daiku は [OpenAI Responses API](https://developers.openai.com/api/reference/responses/overview) を介してモデルの応答をストリーミング。

## Conversation Control

- Steering: `/steer <instruction>` で実行中のターンに追加指示を反映
- Follow-up: `/follow-up <task>` で現在のターンの正常終了後に実行する依頼を予約
- Cancellation: `/cancel` または `Ctrl+C` で実行中のターンを中断

## Execution Control

- ツール並列実行
- ループ・ツール実行上限
- APIリトライ

## Execution Limit

- ワークスペース設定
- プロセス隔離

## Context Management

- モデル入力の構築（指示・ツール定義・会話履歴）
- 長いツール出力の切り詰め
- 入力トークン使用量の監視
- コンテキストの自動圧縮（Responses API）
