//! L2 entry points for the **worker process only**. Never load plugin code into
//! the host. Start a fresh worker per call and enforce a separate process deadline.
//! No native host functions or module loader are installed. View actions are
//! untrusted requests and must go through host authorization on activation.

use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, MAX_PLUGIN_JSON_BYTES, MAX_STRING_LEN, ViewSpec,
};
use rquickjs::{Context, Runtime};
use serde::Deserialize;
use std::{
    io::{self, BufRead, Write},
    time::{Duration, Instant},
};

pub const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
pub const TIME_LIMIT: Duration = Duration::from_secs(3);
pub const MAX_RESPONSE_FRAME_BYTES: usize = MAX_PLUGIN_JSON_BYTES + 4096;
const MAX_FRAME: usize = 2 * MAX_PLUGIN_JSON_BYTES;

fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::ValidationFailed,
        "worker rejected script or view",
    )
}

/// The script defines a synchronous main(input: string) returning a ViewSpec.
/// Each invocation has its own globals, heap, stack and interrupt handler.
/// This callback cooperatively interrupts bytecode only. The standalone binary
/// enforces the wall deadline independently, including time in native functions.
pub fn execute(source: &str, input: &str, timeout: Duration) -> DomainResult<ViewSpec> {
    if source.len() > MAX_PLUGIN_JSON_BYTES || input.len() > MAX_STRING_LEN {
        return Err(DomainError::new(
            ErrorCode::PayloadTooLarge,
            "worker input exceeds limit",
        ));
    }
    let deadline = Instant::now() + timeout.min(TIME_LIMIT);
    let runtime = Runtime::new().map_err(|_| invalid())?;
    runtime.set_memory_limit(MEMORY_LIMIT);
    runtime.set_max_stack_size(512 * 1024);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime).map_err(|_| invalid())?;
    let output = context.with(|ctx| {
        ctx.globals().set("__dotools_input", input)?;
        let script = format!("JSON.stringify((function(input) {{ 'use strict';\n{source}\n; return main(input); }})(globalThis.__dotools_input))");
        ctx.eval::<String, _>(script)
    });
    if Instant::now() >= deadline {
        return Err(DomainError::new(
            ErrorCode::Timeout,
            "worker execution deadline exceeded",
        ));
    }
    let json = output.map_err(|_| invalid())?;
    if json.len() > MAX_PLUGIN_JSON_BYTES {
        return Err(DomainError::new(
            ErrorCode::PayloadTooLarge,
            "worker view exceeds limit",
        ));
    }
    serde_json::from_str(&json).map_err(|_| invalid())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    jsonrpc: String,
    id: String,
    method: String,
    params: Params,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    source: String,
    #[serde(default)]
    input: String,
}

/// One bounded JSON-RPC line in, one JSON-RPC line out. Use only in a dedicated
/// worker with an independent watchdog and a parent-side process deadline.
pub fn run_once(reader: impl BufRead, mut writer: impl Write) -> io::Result<()> {
    let mut buf = Vec::new();
    reader
        .take(MAX_FRAME as u64 + 1)
        .read_until(b'\n', &mut buf)?;
    let mut id = None;
    let result = (|| {
        if buf.len() > MAX_FRAME || !buf.ends_with(b"\n") {
            return Err(invalid());
        }
        let req: Request = serde_json::from_slice(&buf).map_err(|_| invalid())?;
        if req.jsonrpc != "2.0" || req.method != "render" || req.id.len() > 128 {
            return Err(invalid());
        }
        id = Some(req.id);
        execute(&req.params.source, &req.params.input, TIME_LIMIT)
    })();
    let reply = match result {
        Ok(view) => serde_json::json!({"jsonrpc":"2.0", "id":id, "result":view}),
        Err(e) => {
            serde_json::json!({"jsonrpc":"2.0", "id":id, "error":{"code":e.code.to_jsonrpc_code(), "message":e.message}})
        }
    };
    let encoded = serde_json::to_vec(&reply)?;
    if encoded.len() + 1 > MAX_RESPONSE_FRAME_BYTES {
        let err_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": ErrorCode::PayloadTooLarge.to_jsonrpc_code(),
                "message": "worker response frame exceeds wire limit"
            }
        });
        serde_json::to_writer(&mut writer, &err_reply)?;
    } else {
        writer.write_all(&encoded)?;
    }
    writer.write_all(b"\n")?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temperature_preflight_worker_render_only_accepts_physical_decimal_celsius() {
        let source = include_str!("../../../examples/plugins/temperature-converter/main.js");
        let render = |input: &str| {
            let frame = serde_json::json!({"jsonrpc":"2.0","id":"temperature","method":"render","params":{"source":source,"input":input}});
            let mut out = Vec::new();
            run_once(format!("{frame}\n").as_bytes(), &mut out).unwrap();
            let reply: serde_json::Value = serde_json::from_slice(&out).unwrap();
            reply["result"]["body"].as_str().unwrap().to_owned()
        };
        for (input, expected) in [
            ("25", "77.00 °F = 298.15 K"),
            ("-40", "-40.00 °F = 233.15 K"),
            ("-273.15", "0.00 K"),
            ("+0.5", "273.65 K"),
        ] {
            assert!(render(input).contains(expected), "{input}");
        }
        for input in ["-300", "-273.151", "0x10", "1e3", "bad", "Infinity", "0b10"] {
            let text = render(input);
            assert!(
                text.contains("-273.15") && text.contains("十进制"),
                "{input}: {text}"
            );
        }
    }

    #[test]
    fn returns_typed_view_and_never_interpolates_input() {
        let js = "function main(input){return {view:'detail',title:typeof require,body:input}}";
        let input = "'; throw new Error(); //";
        let view = execute(js, input, TIME_LIMIT).unwrap();
        assert!(
            matches!(view, ViewSpec::Detail { title, body, .. } if title == "undefined" && body == input)
        );
        let frame = serde_json::json!({"jsonrpc":"2.0","id":"42","method":"render","params":{"source":js,"input":"hello"}});
        let mut out = vec![];
        run_once(format!("{frame}\n").as_bytes(), &mut out).unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(reply["id"], "42");
        assert_eq!(reply["result"]["body"], "hello");
    }

    #[test]
    fn interrupts_infinite_loop_and_bounds_heap_and_output() {
        assert_eq!(
            execute(
                "function main(){while(true){}}",
                "",
                Duration::from_millis(30)
            )
            .unwrap_err()
            .code,
            ErrorCode::Timeout
        );
        assert!(execute("function main(){return {view:'detail',title:'x',body:String(new ArrayBuffer(64*1024*1024).byteLength)}}", "", TIME_LIMIT).is_err());
        assert_eq!(
            execute(
                "function main(){return {view:'detail',title:'x',body:'a'.repeat(300000)}}",
                "",
                TIME_LIMIT
            )
            .unwrap_err()
            .code,
            ErrorCode::PayloadTooLarge
        );
        assert!(execute("function main(){return {view:'webview'}}", "", TIME_LIMIT).is_err());
    }
}
