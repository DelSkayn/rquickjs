use rquickjs::{
    class::Trace, CatchResultExt, Class, Context, FromJs, IntoJs, JsLifetime, Module, Runtime,
    Value,
};

#[derive(Debug, PartialEq, Eq, FromJs, IntoJs)]
struct Plain {
    r#type: u32,
}

#[derive(Debug, PartialEq, Eq, FromJs, IntoJs)]
#[qjs(rename_all = "UPPERCASE")]
struct Renamed {
    r#type: u32,
}

#[derive(Trace, JsLifetime)]
#[rquickjs::class]
pub struct TestClass {
    #[qjs(get)]
    r#type: u32,
}

#[rquickjs::methods]
impl TestClass {
    #[qjs(constructor)]
    pub fn new() -> Self {
        TestClass { r#type: 3 }
    }

    pub fn r#match(&self) -> u32 {
        4
    }

    #[qjs(get)]
    pub fn r#enum(&self) -> u32 {
        5
    }
}

impl Default for TestClass {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Trace, JsLifetime)]
#[rquickjs::class]
#[allow(non_camel_case_types)]
pub struct r#yield<'js> {
    #[qjs(get)]
    value: Value<'js>,
}

#[rquickjs::methods]
impl<'js> r#yield<'js> {
    #[qjs(constructor)]
    pub fn new(value: Value<'js>) -> Self {
        Self { value }
    }
}

#[rquickjs::module]
#[allow(non_upper_case_globals)]
mod test_mod {
    pub const r#type: u32 = 6;

    #[rquickjs::function]
    pub fn r#match() -> u32 {
        7
    }
}

pub fn main() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();

    ctx.with(|ctx| {
        let global = ctx.globals();
        global.set("plain", Plain { r#type: 1 }).unwrap();
        global.set("renamed", Renamed { r#type: 2 }).unwrap();
        Class::<TestClass>::define(&global).unwrap();
        Class::<r#yield>::define(&global).unwrap();
        Module::declare_def::<js_test_mod, _>(ctx.clone(), "test").unwrap();

        let plain: Plain = ctx.eval("({ type: 1 })").unwrap();
        assert_eq!(plain, Plain { r#type: 1 });
        let renamed: Renamed = ctx.eval("({ TYPE: 2 })").unwrap();
        assert_eq!(renamed, Renamed { r#type: 2 });

        Module::evaluate(
            ctx.clone(),
            "main",
            r#"
            import * as test from "test";
            let instance = new TestClass();
            let values = [
                plain.type,
                renamed.TYPE,
                instance.type,
                instance.match(),
                instance.enum,
                test.type,
                test.match(),
                new globalThis.yield(8).value,
            ];
            if (values.join() !== "1,2,3,4,5,6,7,8") {
                throw new Error(values.join());
            }
        "#,
        )
        .catch(&ctx)
        .unwrap()
        .finish::<()>()
        .catch(&ctx)
        .unwrap();
    });
}
