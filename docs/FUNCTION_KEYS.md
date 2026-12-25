# App function keys

[中文](#应用功能键接口)

## Configuration

The optional `function_keys` array in `config.json` defaults to `[]`. Windows preserves the array. Only macOS applies the rules.

```json
{
  "function_keys": [
    {"app": "com.example.viewer", "from": "f7", "to": "f7"},
    {"app": "com.example.viewer", "from": "shift+f4", "to": "shift+f16"}
  ]
}
```

| Field | Meaning |
| --- | --- |
| `app` | Full bundle identifier, matched without regard to ASCII case. Wildcards are invalid. |
| `from` | F1–F12 with optional `ctrl`, `alt`, `shift` and `cmd` modifiers joined by `+`. |
| `to` | Output shortcut. An omitted or empty string sends the original combination. F13–F20 are valid only as outputs. |

The editor updates a rule with the same app and input. In a configuration file, the first valid entry for each pair wins. For a selected key, combinations without an explicit match keep their modifiers and send the standard F key. The F7 rule above also passes ⇧F7 through.

## Local IPC

The settings window and resident process exchange one JSON object per line. The examples below show individual messages. macOS uses protocol 5. Windows stays on protocol 4 and omits the function key recording messages. A version mismatch ends the connection after the server's `hello`.

On macOS the optional `State.function_key_notice` string reports mapping conflicts, device errors or a pending recovery in the current UI language. The settings window keeps the last result visible when it regains focus. A later successful application clears the notice. A missing field means there is no notice, including on older clients and Windows. Use the `apply` response to check whether the configuration was saved.

1. The settings client sends `hello`. On a successful handshake the server replies with `hello` and an initial `state`.

```json
{"type":"hello","protocol":5,"role":"settings"}
```

2. The client sends one recording request at a time with an increasing unsigned 64-bit sequence number. The editor tracks which field to fill.

```json
{"type":"record_function","seq":7}
```

3. To stop the current recording, the client can send the following message.

```json
{"type":"cancel_record"}
```

4. While connected, the client receives a `recorded` outcome for the active request. A successful result fills the draft only.

```json
{"type":"recorded","outcome":{"type":"captured","shortcut":"shift+f4"}}
```

Esc, loss of focus or a 15-second timeout can produce `{"type":"cancelled"}` as the outcome. A refusal returns `{"type":"rejected","shortcut":null,"reason":"…"}`. Recording requires Accessibility permission, an active settings window, an unpaused resident process and Hyper Key turned off. The server follows the result with a `state` message whose `ack` matches the request's `seq`. Ignore late results after cancelling or leaving the page.

For an active recording, `cancel_record` returns a `cancelled` outcome followed by `state.ack` for the original `record_function` request. With no recording in progress, it sends no reply. If the settings client disconnects, the server stops recording without sending a result or acknowledgement.

The editor validates a captured input against F1–F12 and keeps the previous value if the key is out of range. Capturing an output replaces its key and modifiers together. Cancelling preserves both. Clearing the input leaves the draft incomplete. Clearing the output selects the standard F key. Clearing a field or resetting the form sends no `apply` message.

**Save rule** sends `apply` with a new `seq` and the full `config`. Omitting `function_keys` in `apply` preserves the rules. Sending `[]` clears them. A successful `import` replaces the entire configuration. Check for `error` before treating an acknowledgement as a successful disk write. **Reset form** changes only the editor.

## 应用功能键接口

上方示例依次为[配置片段](#configuration)和[本地 IPC 消息](#local-ipc)。仅 macOS 执行规则，Windows 保留配置。首次读取缺少 `function_keys` 的文件时，规则列表为空。

- `app` 为完整的应用标识，匹配时忽略 ASCII 大小写，禁止通配符。`from` 由 F1–F12 和可选修饰键组成。`to` 缺省或为空字符串时发送原组合。F13–F20 仅用于输出。
- 编辑器按应用和输入组合更新规则。配置文件出现重复时保留第一条有效规则。同一个 F 键的其他组合保留修饰键，例如只配置 F7 时，⇧F7 仍发送 ⇧F7。
- 每行一条 JSON 消息。macOS 的 `hello` 使用协议 5 和角色 `settings`。Windows 使用协议 4，不提供功能键录入消息。版本不匹配时服务端回复 `hello` 后断开。
- macOS 的可选字符串 `State.function_key_notice` 使用当前界面语言，说明映射冲突、设备错误或尚未完成的恢复。切回设置时仍显示最近一次结果，下次应用成功后清除。旧版本或 Windows 缺少该字段时按无提示处理。配置是否已保存仍以 `apply` 的响应为准。
- 设置窗口须处于前台，常驻程序须已获辅助功能权限且未暂停，Hyper Key 须关闭。客户端每次只发送一条 `record_function` 请求，以递增的无符号 64 位整数 `seq` 标识请求，在本地记住要填写的字段。
- 服务端通过 `recorded.outcome` 返回结果。`captured` 携带 `shortcut`，仅回填草稿。`cancel_record`、Esc、失焦或约 15 秒超时可产生 `cancelled`。拒绝录入时 `rejected` 携带 `reason`，`shortcut` 为 `null`。取消或切页后忽略迟到结果。
- 录入中发送 `cancel_record` 时，服务端先返回 `cancelled`，再用 `state.ack` 确认原 `record_function` 的 `seq`。没有进行中的录入时不回包。设置客户端断开连接时，服务端结束录入，不再发送结果和确认消息。
- 客户端只接受 F1–F12 作为触发键，超出范围时保留原值。成功录入目标键会同时替换主键与修饰键，取消录入则全部保留。清除触发键后需重新设置才能保存，清除目标键后恢复标准功能键。清除单个字段和重置表单都不会发送 `apply`。
- 录入结果之后的 `state.ack` 对应原请求的 `seq`。「保存规则」以新的序号和完整配置发送 `apply`。省略 `function_keys` 时保留原规则，显式传入 `[]` 时清空。成功的 `import` 整体替换配置。写入失败也会有确认消息，客户端须检查 `error`。「重置表单」只影响编辑区。
