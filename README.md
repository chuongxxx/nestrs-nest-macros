# nestrs-nest-macros

Native compile-time Nest Core registration macros.

[Framework and examples](https://github.com/nestrust/nestrs-nest).

The parser accepts static types and module expressions in one `imports` list.
Providers accept classes and descriptors in declaration order. This illustrates
the declaration syntax under review. It has not been compiled.

```rust
#[Module({
    imports: [ConfigModule::for_root(options()), HttpModule],
    controllers: [],
    providers: [
        PageService,
        { provide: RATE_LIMIT, inject: [ConfigService],
          useFactory: |config: Arc<ConfigService>| config.rate_limit() },
        { provide: APP_FILTER, useClass: OptimisticLockFilter },
        { provide: APP_FILTER, useClass: FormatErrorFilter },
        { provide: APP_INTERCEPTOR, useClass: FormatResponseInterceptor },
        { provide: APP_GUARD, useClass: UserThrottlerGuard },
    ],
    middleware: true,
})]
#[derive(Default)]
pub struct AppModule;
```

Module expressions must implement Core's `IntoModuleDefinition`. Core also awaits
`Send + 'static` futures producing a supported definition. The `middleware` flag requires a `NestModule`
implementation. Bare PascalCase enhancer paths request DI. Wrap a value in
parentheses to bypass class inference.

When Core enables `typed-http-binding`, Rust types used by `#[Body]`,
`#[Query]` and `#[Param]` and implementing Serde
deserialization are decoded automatically when the transport or a pipe has
not already supplied the typed value. Names and type aliases have no special
meaning. Use `#[Body(native)]` to opt out of Serde decoding, or
`#[Body(json)]` / `Json<T>` to require it explicitly. Parameter pipes run
first. When a typed parameter implements both Serde and `validator::Validate`,
an installed `ValidationPipe` picks up its rules without a per-type registry
entry. Custom explicit pipe registration overrides the inferred rules.
Use `Arc<T>` when a pipe shares a non-`Clone` value with the handler.
Older Core releases keep the legacy binding mode. Parameter pipes can be positional or declared with
`#[Param("id", { pipes: [ParseUUIDPipe] })]`.

## WebSocket gateways

Use the attribute re-export from the WebSocket package. Register the gateway in
a module's providers. The WS and Socket.IO adapters discover that provider at
startup. Handlers can use request-scoped dependencies and guards.

```rust,ignore
use nest_websockets::{WebSocketGateway, WsResponse};
use serde_json::Value;

#[derive(Default)]
struct Echo;

#[WebSocketGateway(namespace = "/")]
impl Echo {
    #[SubscribeMessage("echo")]
    async fn echo(&self, #[MessageBody] data: Value) -> WsResponse {
        WsResponse { event: "reply".into(), data }
    }
}
```

### Swagger return-type metadata

Enable the optional `swagger-response-metadata` feature to expose named HTTP
handler return types to a compatible Swagger scanner. It adds controller
metadata only; it does not change argument binding or HTTP serialization.
Opaque returns, SSE, redirects, templates and manually handled responses do
not expose an automatic schema. Swagger applications can explicitly describe
those responses. The default macro expansion does not enable this feature.
