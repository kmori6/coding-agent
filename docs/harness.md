# ハーネス仕様

Daiku は、LLM の推論と判断を活かすために、必要十分なエージェントループと5つのツールを提供する。

## コアループ

通常のターンは次の流れで進む。

```mermaid
flowchart TD
    A[ユーザー入力を履歴に追加] --> B[コンテキストを構築]
    B --> C[LLM の応答をストリーミング]
    C --> D[正常に完了した応答を履歴に追加]
    D --> E{ローカルツールの呼び出しあり？}
    E -->|あり| F[ツールを実行]
    F --> G[ツール結果を履歴に追加]
    G --> B
    E -->|なし、最終回答あり| H[ターン終了]
```

## ターン

- 引数なしの `daiku` は、標準入力と標準出力が端末の場合に対話画面を開く。`daiku "依頼"` は引数を1ターン実行し、回答を標準出力に出して終了する。
- 対話画面でターンの実行中に送信した通常のメッセージは、同じターンの次の推論に渡す。ツール呼び出しのない応答でも、追加の入力がある場合や、概要文だけで最終回答がまだない場合は推論を続ける。
- `/follow-up <task>` は対話モードで別のターンを予約する。現在のターンが正常に終わったら、登録順に実行する。
- `Ctrl+C` で実行中のターンを中断する。中断前のファイル変更やコマンドの副作用は残ることがある。

## モデルとの通信

- OpenAI Responses API のストリームから、概要文、本文、ウェブ検索の進捗を受け取る。応答が正常に完了した時点で、その応答を確定する。
- 応答テキストが届く前の一時的な API エラーは、待ち時間を延ばしながら最大5回再試行する。応答テキストが届いた後の失敗は、そのターンのエラーとして扱う。

## ツール

| ツール | 役割 |
| --- | --- |
| `read` | UTF-8 テキストファイルを、指定した行から最大200行まで行番号付きで読む。 |
| `write` | 既存のディレクトリに新しい UTF-8 テキストファイルを作成する。 |
| `edit` | 既存ファイル内で指定した文字列が1か所だけ完全一致するときに置換する。 |
| `shell` | ワークスペースでコマンドを実行し、標準出力・標準エラー・終了ステータスを返す。 |
| `web_search` | OpenAI Responses API が推論中にウェブを検索し、ページを取得する。 |

- ローカルツールは、正常に完了した応答を履歴に保存してから実行する。同じ応答内の呼び出しを並列に実行し、全件が終わった時点で、モデルが呼び出した順に結果を保存する。保存前に中断した場合は、その一組の結果を中断として記録する。
- ローカルツールの出力は履歴に保存する前に最大10 KiBに切り詰める。
- `read`、`write`、`edit` の対象はワークスペース内に制限する。`shell` は Linux の Bubblewrap でプロセスを隔離し、ワークスペースと一時領域 `/tmp` に書き込める。ネットワーク接続は利用できる。

## 実行上限

| 設定 | 上限 |
| --- | --- |
| `TASK_MAX_SECS` | ターン全体の実行時間。API の再試行待ちとローカルツールの実行を含む。 |
| `TASK_MAX_STEPS` | ターン内のモデルへのリクエスト試行回数。再試行も1回と数える。 |
| `TOOL_MAX_SECS` | 個々のローカルツール呼び出しの実行時間。 |

## コンテキスト

`AGENTS.md` があれば各リクエストの先頭の `user` 項目に1回添える。ツールの定義は `tools` に渡す。

### 通常の会話

```text
input
  [developer] Daiku 組み込みの固定ルール
  [user]      AGENTS.md の作業ガイダンス
  [user]      README のタイトルは？
  [assistant] daiku です。
  [user]      起動方法は？
```

### 複数のツールを実行した後

```text
input
  [developer]            Daiku 組み込みの固定ルール
  [user]                 AGENTS.md の作業ガイダンス
  [user]                 README.md と Cargo.toml の先頭行を確認して
  [function_call]        call_1  read(path="README.md", start_line=1, line_count=1)
  [function_call]        call_2  read(path="Cargo.toml", start_line=1, line_count=1)
  [function_call_output] call_1  1 | # daiku
  [function_call_output] call_2  1 | [package]
```

### 履歴を圧縮した後

```text
input
  [developer]  Daiku 組み込みの固定ルール
  [user]       AGENTS.md の作業ガイダンス
  [compaction] API が返した圧縮済みの履歴
  [assistant]  インストールは cargo install --locked --path . です。
  [user]       インストール後の起動方法は？
```

### 呼び出しと結果の間に圧縮項目がある場合

```text
input
  [developer]            Daiku 組み込みの固定ルール
  [user]                 AGENTS.md の作業ガイダンス
  [function_call]        call_1  read(path="README.md", start_line=1, line_count=1)
  [compaction]           最新の圧縮項目
  [function_call_output] call_1  1 | # daiku
```

履歴は最新の `compaction` 以降を渡す。圧縮境界をまたぐ呼び出しは、元の順序で `compaction` の前に添える。

API の入力トークン数を追跡し、`CONTEXT_COMPACT_TOKENS` で圧縮のしきい値を指定する。

## セッション

- Daiku 本体は、ワークスペース外の `~/.daiku/sessions/` にセッションごとに1つの JSONL を保存する。先頭行にワークスペースを記録し、後続行に会話履歴、ターンの終了結果、トークン使用量を追記する。
- `daiku session list` は各ファイルの先頭行から一覧を作る。`--resume <session-id>` は該当ファイルの履歴を元のワークスペースから引き継ぐ。
- 再開時に結果の記録がないツール呼び出しには、結果不明の記録を補う。再試行は作業状態を確認してから判断する。
