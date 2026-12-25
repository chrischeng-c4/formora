# Agent 操作介面

新的入口是 [operations](operations.md)：`formora ops list` 列出全部功能。本頁說明仍可使用的舊指令。

CLI 和 MCP 共用 Rust 指令核心。
兩種介面的成功修改都會先儲存，再回傳結果。
一次只允許一個程序寫入場景。
其他程序仍可讀取已儲存的場景。

## 建立與查詢

以下命令適用於 macOS 的開發環境。
先在 repository 根目錄建置。

```sh
cargo build --locked
./target/debug/formora scene init --scene /private/tmp/formora-room.scene.json --demo-room
./target/debug/formora scene inspect --scene /private/tmp/formora-room.scene.json
./target/debug/formora scene schema
```

`init` 不會覆寫既有場景。
`inspect` 不修改場景。
`schema` 輸出操作資料的 JSON Schema，也就是可由程式讀取的欄位規則。

## 修改

先查詢目前的 `revision`，也就是場景版本號。
把版本號放入 `expected_revision`。
以下請求假設場景版本號是 1。

```json
{
  "expected_revision": 1,
  "commands": [
    {"operation": "set_door_duration", "id": "front_door", "duration_seconds": 2.0},
    {"operation": "trigger_door", "id": "front_door", "open": true},
    {"operation": "advance", "seconds": 1.0}
  ]
}
```

把請求存為 `request.json`，再執行：

```sh
./target/debug/formora scene apply --scene /private/tmp/formora-room.scene.json --request request.json
```

成功後，門的進度是 0.5，場景版本號是 2。
也可使用 `--request -` 從標準輸入讀取 JSON。
單次 `apply` 的程序結束後，復原紀錄不會保留。

## 持續操作

```sh
./target/debug/formora scene serve --scene /private/tmp/formora-room.scene.json
```

每一行是一個 JSON 請求。每個回應也只佔一行。
此程序保留復原紀錄，直到程序結束。

```json
{"id":"inspect","name":"scene_inspect","arguments":{}}
{"id":"door","name":"scene_inspect","arguments":{"entity":"door_panel"}}
{"id":"undo","name":"scene_undo","arguments":{"expected_revision":2}}
```

最後一個請求只有在此程序已成功修改過場景時，才有可復原的紀錄。
復原後的版本號仍會增加。

## MCP

```sh
./target/debug/formora mcp --project room.formora
```

讓外部 MCP client 啟動此程序，並連接其標準輸入與標準輸出。
MCP 是 agent 用來發現和呼叫工具的協定。
此介面支援 `2025-11-25`、`2025-06-18` 和 `2025-03-26` 版本，單一 JSON-RPC 訊息上限為 **16 MiB**（16777216 bytes）；超過上限時 server 以 exit code `1` 結束，錯誤寫入標準錯誤，專案檔維持不變。
參考 [MCP 生命週期](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)、
[工具](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)與
[標準輸入輸出傳輸](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)。

### 固定工具組

`tools/list` 只回傳以下 6 個工具，欄位規則與說明皆由 operation 登錄產生，回應 JSON 小於 **16 KiB**：

| 工具 | 對應 operation | 用途 |
|---|---|---|
| `ops_search` | `ops.list` | 列出或搜尋所有已登錄的 operation（例如 `{"search": "parent"}` 會找到 `scene.reparent`） |
| `ops_describe` | `ops.describe` | 查詢單一 operation 的 JSON Schema、單位、預設值與範例 |
| `ops_run` | 任意已登錄 operation | 執行任意 operation，可附帶 `dry_run` 與 `expect_revision` |
| `ops_batch` | `batch.run` | 以單一原子交易執行 1 到 1000 個操作（支援 `$ref` 參照），可附帶 `dry_run` 與 `expect_revision` |
| `project_query` | `scene.query` | 依條件篩選與分頁查詢專案中的 entity |
| `render` | `render.contact_sheet` / `render.image` | 以記憶體渲染回傳 PNG 影像（不需輸出檔案路徑）與 JSON 摘要 |

### 回應與錯誤規則

- `structuredContent` 等於 CLI 的 JSON 封套（含 `ok`、`operation`、`revision`、`changes`、`result`、`warnings` 或 `error`）。
- operation 失敗（`ok: false`）時，`isError` 為 `true`（例如不存在的 operation 會回傳 `op.not_found`）。
- 檢查類 operation（例如 `scene.diagnose`、`validate.run`、`diff.*`）回傳 `ok: true` 且 `result.passed: false` 時，`isError` 為 **`false`**。
- 不存在的 MCP 工具名稱回傳 JSON-RPC 錯誤 `-32602`。
- 初始化完成前不能呼叫工具；通知（notification）不會執行寫入操作。
- MCP 的標準輸出只放協定訊息，啟動失敗與 16 MiB 超限錯誤寫入標準錯誤。

### `render` 影像回傳與上限

- 支援 `view`（單視角，對應 `render.image`）或 `views`（1 到 16 個視角，對應 `render.contact_sheet`，預設 `["front","right","top","iso"]`）、`passes`（0.1 支援單一 pass：`color`、`depth`、`normal`、`object_id`、`wireframe`）與 `engine`（`auto`、`cpu`、`gpu`）。`view` 與 `views` 不可同時提供。
- 不要求提供 `output` 路徑；不會在磁碟寫入暫存檔。
- 尺寸欄位支援 `width` / `height` 或 `cell_size`：
  - 每邊範圍：`16..=2048` 像素（超過回傳 `render.size_limit`）；contact sheet 總寬高亦不得超過 `2048`。
  - 預設：單視角為 `768x768`；未指定尺寸的 4 視角 contact sheet 為總尺寸 `768x768`（`cell_size = 384`）。指定 `cell_size = 512` 時為 `1024x1024`，與 CLI `formora render contact-sheet --views front,right,top,iso --cell-size 512 --engine cpu` 逐像素完全相同。
- 編碼後 PNG 超過 **8 MiB**（8388608 bytes）時回傳 `limit.exceeded`（`isError: true`）。
- 成功時 `content` 同時包含 `{"type": "image", "mimeType": "image/png", "data": "<base64>"}` 與 JSON 摘要文字，`structuredContent` 為相同摘要封套（`result` 含 `width`、`height`、`pass`、`engine`、`png_bytes` 等欄位）。

### 並行存取

使用 `--project FOLDER` 時，MCP 程序**不**長期持有寫入鎖：

- 讀取與渲染不拿鎖；每次呼叫都讀取磁碟上最新的 `revision`。
- 只有實際寫入（非 `dry_run` 的 `edit`）時才會短暫取得鎖，寫完立即釋放。
- 同一專案可以同時以 CLI 與 MCP 操作；MCP 連線期間由 CLI 修改的內容，下一次 `project_query` 會立即看到新的 `revision`。

### 舊工具對照

已移除手寫的舊 MCP 工具，改由固定工具組呼叫對應 operation：

| 舊 MCP 工具 | 改用 |
|---|---|
| `scene_inspect` | `ops_run` 呼叫 `scene.inspect` |
| `scene_apply` | `ops_batch`（或單步用 `ops_run`） |
| `scene_undo` | `ops_run` 呼叫 `history.undo` |
| `scene_diagnose` | `ops_run` 呼叫 `scene.diagnose` |
| `usd_export` | `ops_run` 呼叫 `usd.export` |
| `model_package_schema` | `ops_run` 呼叫 `model.schema` |
| `model_import` | `ops_run` 呼叫 `model.import` |
| `material_project_schema` | `ops_run` 呼叫 `material.schema` |
| `material_inspect` | `ops_run` 呼叫 `material.inspect` |
| `material_sample` | `ops_run` 呼叫 `material.sample` |
| `material_import` | `ops_run` 呼叫 `material.import` |

舊的 `--scene PATH` 參數仍保留給既有單檔場景與 `--features preview` 的 `mcp --scene PATH --preview` 使用，但不再暴露舊工具；所有 MCP 連線都只回傳上述 6 個工具。

## 外部 client 測試

在獨立的 Python 環境安裝測試依賴後執行：

```sh
python3 -m pip install -r tools/requirements-mcp.txt
python3 tools/mcp_smoke.py target/debug/formora
```

測試使用官方 Python MCP SDK 2.3.0。
它會檢查初始化、6 個工具的 schema 與回應大小（< 16 KiB）、`ops_search`、`ops_describe`、`ops_run`、`ops_batch`、`project_query`、`render`（與 CLI `render contact-sheet --engine cpu` 像素相同）、並行 CLI 修改可見性、`isError` 規則、版本衝突與復原。
測試只使用新建的暫存專案。

使用 `--features preview` 建置後，可用 `mcp --scene PATH --preview` 同時提供[原生成果視窗](preview.md)。
視窗與 MCP 共用同一個 session。
此介面的測試通過不能作為 milestone 0.1 的完整驗收。

Shared mesh assets use the same tools. See [mesh assets](mesh-assets.md) for
`set_mesh_asset`, `set_mesh_vertices`, `delete_mesh_asset`, and asset inspection.
See [polygon assets](polygon-assets.md) for a complete polygon example.
All wire JSON object keys must be unique. Ambiguous requests fail before any command runs.
