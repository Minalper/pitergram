use oxigram_core::tr;
use std::{fs::File, io::Read, path::PathBuf};
use wasmi::{Config, EnforcedLimits, Engine, Linker, Module, Store, StoreLimitsBuilder};

const MAX_MODULE: usize = 32 * 1024;
const MAX_TEXT: usize = 16 * 1024;

pub fn wire(window: &crate::AppWindow) {
    let Some(path) = std::env::var_os("PITERGRAM_COMPOSER_WASM").map(PathBuf::from) else {
        return;
    };
    if !path.is_absolute() || !path.is_file() {
        return;
    }
    window.set_plugin_enabled(true);
    window.on_transform_selection(move |anchor, cursor| {
        let Some(ui) = crate::ui() else { return };
        if ui.get_stage() != "ready"
            || !ui.get_chat_open()
            || !ui.get_chat_can_post()
            || crate::tg().is_locked()
        {
            return;
        }
        if anchor == cursor {
            return crate::menus::toast(tr!("Select text first"));
        }
        let mut bytes = Vec::new();
        let read =
            File::open(&path).and_then(|f| f.take(MAX_MODULE as u64 + 1).read_to_end(&mut bytes));
        if let Some((draft, end)) = read
            .ok()
            .and_then(|_| apply(&bytes, &ui.get_composer_text(), anchor, cursor))
        {
            ui.invoke_insert_picker_text(draft.into(), end);
        } else {
            crate::menus::toast(tr!("WASM transform failed"));
        }
    });
}

fn apply(bytes: &[u8], draft: &str, anchor: i32, cursor: i32) -> Option<(String, i32)> {
    let range = anchor.min(cursor) as usize..anchor.max(cursor) as usize;
    let input = draft.get(range.clone())?;
    if input.is_empty() || input.len() > MAX_TEXT || bytes.len() > MAX_MODULE {
        return None;
    }
    let mut config = Config::default();
    config
        .consume_fuel(true)
        .allow_start_fn(false)
        .enforced_limits(EnforcedLimits::strict());
    let engine = Engine::new(&config);
    let module = Module::new(&engine, bytes).ok()?;
    if module.imports().next().is_some() {
        return None;
    }
    let limits = StoreLimitsBuilder::new()
        .memories(1)
        .memory_size(65536)
        .tables(0)
        .trap_on_grow_failure(true)
        .build();
    let mut store = Store::new(&engine, limits);
    store.limiter(|limits| limits);
    store.set_fuel(1_000_000).ok()?;
    let instance = Linker::new(&engine)
        .instantiate_and_start(&mut store, &module)
        .ok()?;
    let memory = instance.get_memory(&store, "memory")?;
    let transform = instance
        .get_typed_func::<i32, i32>(&store, "transform")
        .ok()?;
    memory.write(&mut store, 0, input.as_bytes()).ok()?;
    let len = transform.call(&mut store, input.len() as i32).ok()? as usize;
    if !(1..=MAX_TEXT).contains(&len) {
        return None;
    }
    let output = std::str::from_utf8(memory.data(&store).get(..len)?).ok()?;
    if output.contains('\0') {
        return None;
    }
    let end = i32::try_from(range.start + len).ok()?;
    let mut result = draft.to_owned();
    result.replace_range(range, output);
    Some((result, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_selected_bytes_change() {
        let wasm = wat::parse_str(include_str!("../plugins/uppercase.wat")).unwrap();
        let draft = "a🙂hiЯb";
        assert_eq!(apply(&wasm, draft, 9, 5), Some(("a🙂HIЯb".into(), 9)));
        assert_eq!(apply(&wasm, draft, 5, 5), None);
        assert_eq!(apply(&wasm, draft, 3, 5), None);
        let max = "a".repeat(MAX_TEXT);
        assert_eq!(
            apply(&wasm, &max, 0, MAX_TEXT as i32).unwrap().0,
            max.to_uppercase()
        );
        assert_eq!(apply(&wasm, &(max + "a"), 0, MAX_TEXT as i32 + 1), None);
    }

    #[test]
    fn sandbox_rejects_unsafe_modules_and_results() {
        for (extra, body) in [
            (
                r#"(import "wasi_snapshot_preview1" "proc_exit" (func (param i32)))"#,
                "local.get 0",
            ),
            ("(func $init) (start $init)", "local.get 0"),
            ("(table 1 funcref)", "local.get 0"),
            ("", "loop br 0 end local.get 0"),
            ("", "i32.const 1 memory.grow drop local.get 0"),
            ("", "i32.const 0 i32.const 255 i32.store8 i32.const 1"),
            ("", "i32.const -1"),
            ("", "i32.const 16385"),
            ("", "i32.const 0"),
        ] {
            let source = format!(
                r#"(module {extra} (memory (export "memory") 1)
                (func (export "transform") (param i32) (result i32) {body}))"#
            );
            assert_eq!(
                apply(&wat::parse_str(&source).unwrap(), "Hi", 0, 2),
                None,
                "{source}"
            );
        }
    }
}
