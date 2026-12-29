//! What the decoder allocates. One test in its own binary: the counters are global, so another
//! test on another thread would add to them.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use kiwi_schema::{Def, DefKind, Field, Schema, TYPE_UINT, Value};

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        PEAK.fetch_max(
            LIVE.fetch_add(layout.size(), Relaxed) + layout.size(),
            Relaxed,
        );
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn message(name: &str, field: &str, type_id: i32, is_array: bool) -> Def {
    let field = Field {
        name: field.into(),
        type_id,
        is_array,
        value: 1,
    };
    Def::new(name.into(), DefKind::Message, vec![field])
}

#[test]
fn a_message_holds_its_fields_and_nothing_more() {
    let schema = Schema::new(vec![
        message("Shape", "size", TYPE_UINT, false),
        message("List", "shapes", 0, true),
    ]);

    // A field repeated a million times: the values it replaces do not pile up.
    let mut bytes = [1, 10].repeat(1_000_000);
    bytes.push(0);
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    Value::decode(&schema, 0, &bytes).unwrap();
    let extra = PEAK.load(Relaxed) - before;
    assert!(extra < 1 << 20, "{extra} bytes");

    // 16,384 shapes with one field each: a value in the array, and a name with its value.
    let mut bytes = vec![1, 0x80, 0x80, 1];
    bytes.extend([1, 10, 0].repeat(16_384));
    bytes.push(0);
    let before = LIVE.load(Relaxed);
    let list = Value::decode(&schema, 1, &bytes).unwrap();
    let each = (LIVE.load(Relaxed) - before) / 16_384;
    assert_eq!(list.get("shapes").unwrap().len(), 16_384);
    assert!((96..100).contains(&each), "{each} bytes");
}
