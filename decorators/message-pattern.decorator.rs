use proc_macro::TokenStream;
use quote::quote;
use syn::{Expr, ImplItem, ItemImpl, Meta, Token, punctuated::Punctuated};

pub fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream, String> {
    let source = input.to_string();
    if !source.contains("MessagePattern")
        && !source.contains("EventPattern")
        && !source.contains("Grpc")
    {
        return crate::provider::expand(args, input, true);
    }
    let Ok(mut item) = syn::parse::<ItemImpl>(input.clone()) else {
        return crate::provider::expand(args, input, true);
    };
    let mut handlers = Vec::new();
    let mut grpc_handlers = Vec::new();
    for part in &mut item.items {
        let ImplItem::Fn(method) = part else { continue };
        let mut patterns = Vec::new();
        let mut grpc = None;
        for attr in std::mem::take(&mut method.attrs) {
            let event = attr.path().is_ident("EventPattern");
            if let Some(kind) = attr
                .path()
                .get_ident()
                .map(ToString::to_string)
                .filter(|s| {
                    matches!(
                        s.as_str(),
                        "GrpcMethod"
                            | "GrpcStreamMethod"
                            | "GrpcStreamCall"
                            | "GrpcServerStreamMethod"
                            | "GrpcClientStreamMethod"
                    )
                })
            {
                let values = if matches!(attr.meta, Meta::Path(_)) {
                    Punctuated::new()
                } else {
                    attr.parse_args_with(Punctuated::<Expr, Token![,]>::parse_terminated)
                        .map_err(|e| e.to_string())?
                };
                if values.len() > 2 || grpc.is_some() {
                    return Err("Expected one gRPC binding with optional service and method".into());
                }
                let mut values = values.into_iter();
                let mut optional = || {
                    values
                        .next()
                        .map(|v| quote!(Some(#v)))
                        .unwrap_or_else(|| quote!(None))
                };
                grpc = Some((kind, optional(), optional()));
                continue;
            }
            if !event && !attr.path().is_ident("MessagePattern") {
                method.attrs.push(attr);
                continue;
            }
            let mut values = attr
                .parse_args_with(Punctuated::<Expr, Token![,]>::parse_terminated)
                .map_err(|e| e.to_string())?
                .into_iter();
            let pattern = values.next().ok_or("Expected a message pattern")?;
            let transport = values
                .next()
                .map(|v| quote!(Some(#v)))
                .unwrap_or_else(|| quote!(None));
            let extras = values.next().map(|v| quote!(.withExtras(#v)));
            if values.next().is_some() {
                return Err("Expected pattern and optional transport".into());
            }
            patterns.push((event, pattern, transport, extras));
        }
        if let Some((kind, service, rpc)) = grpc {
            if !patterns.is_empty() {
                return Err("gRPC and message patterns require separate handlers".into());
            }
            let name = &method.sig.ident;
            let label = syn::LitStr::new(&name.to_string(), name.span());
            let mut args = Vec::new();
            let mut has_payload = false;
            for arg in &mut method.sig.inputs {
                let syn::FnArg::Typed(arg) = arg else {
                    continue;
                };
                let pos = arg
                    .attrs
                    .iter()
                    .position(|a| a.path().is_ident("Payload") || a.path().is_ident("Ctx"));
                let ctx = pos
                    .map(|i| arg.attrs.remove(i).path().is_ident("Ctx"))
                    .unwrap_or(has_payload);
                if ctx {
                    args.push(quote!(metadata.clone()))
                } else {
                    has_payload = true;
                    args.push(quote!(data))
                }
            }
            if !has_payload {
                return Err("Expected a protobuf request argument".into());
            }
            let register = match kind.as_str() {
                "GrpcMethod" => quote!(grpc_unary),
                "GrpcServerStreamMethod" => quote!(grpc_server_streaming),
                "GrpcClientStreamMethod" => quote!(grpc_client_streaming),
                _ => quote!(grpc_streaming),
            };
            let wait = method.sig.asyncness.map(|_| quote!(.await));
            let call = quote!(host.#name(#(#args),*)#wait);
            let output = &method.sig.output;
            let result = if quote!(#output).to_string().contains("Result <") {
                call
            } else {
                quote!(Ok(#call))
            };
            grpc_handlers.push(quote!{
 let path=::nest_microservices::GrpcExplorer::path(::std::any::type_name::<Self>().rsplit("::").next().unwrap(),#label,#service,#rpc,paths)?;
 ::nest_microservices::#register(routes,path,::nest_microservices::RpcContextCreator::<Self>::new(app,#label)?,|host,data,metadata|async move{#result});
 });
            continue;
        }
        if patterns.is_empty() {
            continue;
        }
        let name = &method.sig.ident;
        let label = syn::LitStr::new(&name.to_string(), name.span());
        let mut arguments = Vec::new();
        for arg in &mut method.sig.inputs {
            let syn::FnArg::Typed(arg) = arg else {
                continue;
            };
            let pos = arg
                .attrs
                .iter()
                .position(|a| a.path().is_ident("Payload") || a.path().is_ident("Ctx"))
                .ok_or_else(|| format!("{name}: expected #[Payload] or #[Ctx]"))?;
            let attr = arg.attrs.remove(pos);
            arguments.push(if attr.path().is_ident("Ctx") {
                quote!(ctx.clone())
            } else if matches!(&attr.meta, Meta::Path(_)) {
                quote!(data.clone())
            } else {
                let key = attr.parse_args::<Expr>().map_err(|e| e.to_string())?;
                quote!(data.get(#key).cloned().unwrap_or_default())
            });
        }
        let wait = method.sig.asyncness.map(|_| quote!(.await));
        for (event, pattern, transport, extras) in patterns {
            let decorator = if event {
                quote!(EventPattern)
            } else {
                quote!(MessagePattern)
            };
            handlers.push(quote!{{
 let entry=::nest_microservices::#decorator(#pattern,#transport)#extras;
 if entry.accepts(transport){
 for pattern in entry.patterns.iter().cloned(){
 server.addScopedHandler(pattern,entry.isEventHandler(),::nest_microservices::RpcContextCreator::<Self>::new(app,#label)?,
 |host,data,ctx|async move{::nest_microservices::IntoRpcReply::into_reply(host.#name(#(#arguments),*)#wait)});
 }
 server.registerEntrypoint(entry);
 }
 }});
        }
    }
    if handlers.is_empty() && grpc_handlers.is_empty() {
        return crate::provider::expand(args, input, true);
    }
    let rpc = (!handlers.is_empty()).then(|| {
        quote! {
        ::nest_microservices::ListenerMetadataExplorer::define::<Self>(|app,server,transport|{
        #(#handlers)* Ok(())
        });
        }
    });
    let grpc = (!grpc_handlers.is_empty()).then(|| {
        quote! {
        ::nest_microservices::GrpcExplorer::define::<Self>(|app,routes,paths|{
        #(#grpc_handlers)* Ok(())
        });
        }
    });
    let hook = quote! {#rpc #grpc};
    crate::provider::expand_with_registration(args, quote!(#item).into(), true, &hook.to_string())
}
