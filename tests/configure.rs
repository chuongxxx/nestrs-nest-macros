// Compile the expanded method against the same public signatures as Core,
// without introducing a circular dependency on nest-core.
extern crate self as nest_core;
pub mod injector {
    pub mod module_ref {
        pub struct ModuleRef;
    }
}
use injector::module_ref::ModuleRef;
use nest_macros::Configure;

struct App;
struct Consumer;
struct TrimMiddleware;
trait NestModule {
    fn configure(&self, consumer: &mut Consumer, module: ModuleRef) -> Result<(), String>;
}
impl Consumer {
    #[allow(non_snake_case)]
    fn applyClass<T: 'static>(&mut self) -> Result<&mut Self, String> {
        assert_eq!(
            std::any::TypeId::of::<T>(),
            std::any::TypeId::of::<TrimMiddleware>()
        );
        Ok(self)
    }
    fn apply(&mut self, callback: fn()) -> &mut Self {
        callback();
        self
    }
    #[allow(non_snake_case)]
    fn forRoutes(&mut self, path: &str) -> Result<(), String> {
        if path == "*" {
            Ok(())
        } else {
            Err(path.into())
        }
    }
}
fn log_request() {}
impl NestModule for App {
    #[Configure]
    fn configure(&self, routes: &mut Consumer) -> Result<(), String> {
        routes.apply(crate::TrimMiddleware).forRoutes("*")?;
        routes.apply(log_request).forRoutes("failure")?;
        Ok(())
    }
}
#[test]
fn class_and_callback_propagate_route_errors() {
    assert_eq!(
        App.configure(&mut Consumer, ModuleRef),
        Err("failure".into())
    );
}
