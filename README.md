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

端末で `daiku` を実行すると対話画面が開きます。依頼を引数に渡すと、回答を標準出力に出して終了します。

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

コアループ、会話制御、コンテキスト管理の詳細は [ハーネス仕様](docs/harness.md) に記載しています。

## Tools

`read`、`write`、`edit`、`shell`、`web_search` の5つを使用します。

## LLMs

Daiku は [OpenAI Responses API](https://developers.openai.com/api/reference/responses/overview) を介してモデルの応答をストリーミングします。
