use crate::parser::*;
use std::collections::BTreeMap;

pub(crate) const VERBS: &[&str] = &[
    "get",
    "post",
    "put",
    "patch",
    "delete",
    "options",
    "head",
    "all",
    "search",
    "propfind",
    "proppatch",
    "mkcol",
    "copy",
    "move_route",
    "lock",
    "unlock",
    "query_route",
    "sse",
    "request_mapping",
];
fn string_or_list(t: &[proc_macro::TokenTree]) -> ParseResult<Vec<String>> {
    if syn::parse::<syn::ExprPath>(stream(t)).is_ok() {
        return Ok(vec![code(t)]);
    }
    if let Ok(l) = literal(t) {
        return Ok(vec![l]);
    }
    list(t)?.iter().map(|x| literal(x)).collect()
}
fn versions(t: &[proc_macro::TokenTree]) -> ParseResult<String> {
    if code(t) == "neutral" {
        return Ok("Some(vec![None])".into());
    }
    let vals = if literal(t).is_ok() {
        vec![t.to_vec()]
    } else {
        list(t)?
    };
    // An explicitly empty version array is different from absent metadata.
    // URI versioning expands it into zero routes; other strategies retain it.
    if vals.is_empty() {
        return Ok("Some(Vec::<Option<String>>::new())".into());
    }
    let vals = vals
        .iter()
        .map(|v| {
            if code(v) == "neutral" {
                Ok("None".to_owned())
            } else {
                literal(v).map(|s| format!("Some(({s}).to_owned())"))
            }
        })
        .collect::<ParseResult<Vec<_>>>()?;
    Ok(format!(
        "Some(::nest_core::common::Version(vec![{}]))",
        vals.join(",")
    ))
}
fn strings(v: &[String]) -> String {
    v.iter()
        .map(|x| format!("({x}).to_owned()"))
        .collect::<Vec<_>>()
        .join(",")
}
// The application supplies the combinator and decides how to handle errors.
// Only a *Guards call with class arguments requests nested DI. Ordinary guard
// values and calls with inline arguments retain their original expression.
fn guard_composition(
    ts: &[proc_macro::TokenTree],
    registrations: &mut std::collections::BTreeSet<String>,
    references: Option<&mut Vec<String>>,
    method: Option<&str>,
) -> ParseResult<Option<String>> {
    let Some((last, path)) = ts.split_last() else { return Ok(None) };
    let Some(args) = group(last, proc_macro::Delimiter::Parenthesis) else { return Ok(None) };
    let Ok(function) = syn::parse::<syn::ExprPath>(stream(path)) else { return Ok(None) };
    let Some(segment) = function.path.segments.last() else { return Ok(None) };
    let name = segment.ident.to_string();
    if !name.starts_with(char::is_uppercase) || !name.ends_with("Guards") {
        return Ok(None);
    }
    let args = split_enhancers(&tokens(args.stream()))?;
    let mut types = Vec::new();
    for arg in args {
        if arg.len() != 2 || !(ident(&arg[0], "Di") || ident(&arg[0], "di")) {
            return Ok(None);
        }
        let Some(ty) = group(&arg[1], proc_macro::Delimiter::Parenthesis) else { return Ok(None) };
        types.push(ty.stream().to_string());
    }
    if types.is_empty() {
        return Ok(None);
    }
    if let Some(refs) = references {
        for ty in &types {
            refs.push(enhancer_reference("guards", method, None, &format!("Di({ty})"))?);
        }
    }
    let guards = types.into_iter().map(|ty| {
        registrations.insert(ty.clone());
        format!("::nest_core::helpers::external_context_creator::native_external_enhancers::guard::<{ty}>(module.clone(), host.clone(), context.clone())")
    }).collect::<Vec<_>>();
    Ok(Some(format!("{}({})", code(path), guards.join(","))))
}
fn enhancer_list(
    class: &[String],
    attrs: &[Attribute],
    name: &str,
    target: (Option<&str>, Option<usize>),
    registrations: &mut std::collections::BTreeSet<String>,
    bindings: &mut Vec<String>,
    references: &mut Vec<String>,
) -> ParseResult<String> {
    let (method_name, parameter) = target;
    let mut args = class.to_vec();
    // Legacy Nest decorators are applied from the innermost attribute out.
    // Preserve the argument order of each decorator and the class-before-method
    // scope order, including mixed DI class and inline enhancer instances.
    for attr in attrs.iter().rev().filter(|a| a.name == name) {
        args.extend(split_enhancers(&attr.args)?.iter().map(|t| code(t)));
    }
    let mut entries = Vec::new();
    for arg in args {
        let ts = tokens(arg.parse().map_err(|_| "invalid enhancer expression")?);
        if name == "use_filters" && external_filter_argument(&ts).is_some() {
            if method_name.is_none() {
                return Err("use external_filters for controller-level external filters".into());
            }
            continue;
        }
        entries.push((arg, ts));
    }
    let mut values = Vec::new();
    for (index, (arg, ts)) in entries.into_iter().enumerate() {
        if name == "use_guards" {
            if let Some(call) = guard_composition(&ts, registrations, Some(references), method_name)? {
                bindings.push(format!("::nest_core::helpers::context_utils::native_enhancers::Binding::Guard({index}, ::std::sync::Arc::new({{ let module = __nest_module.clone(); let host = __nest_host.clone(); move |context| {call} }}))"));
                continue;
            }
        }
        references.push(enhancer_reference(name, method_name, parameter, &arg)?);
        if ts.len() == 2
            && matches!(&ts[0],proc_macro::TokenTree::Ident(i) if i.to_string()=="Di" || i.to_string()=="di")
        {
            let proc_macro::TokenTree::Group(g) = &ts[1] else {
                return Err("Di expects a type".into());
            };
            if g.delimiter() != proc_macro::Delimiter::Parenthesis || g.stream().is_empty() {
                return Err("Di expects a type".into());
            }
            let ty = g.stream().to_string();
            registrations.insert(ty.clone());
            let (method, extra) = match name {
                "use_guards" => ("guard", String::new()),
                "use_interceptors" => ("interceptor", String::new()),
                "use_filters" => ("filter", String::new()),
                "use_pipes" => ("pipe", format!("{parameter:?},")),
                _ => return Err("unsupported class enhancer".into()),
            };
            bindings.push(format!("::nest_core::helpers::context_utils::native_enhancers::{method}_for::<{ty}>(__nest_module.clone(),__nest_host.clone(),{extra}{index})"));
        } else if name == "use_filters" && ts.len() == 2 && ident(&ts[0], "Selected") {
            let expr = group(&ts[1], proc_macro::Delimiter::Parenthesis)
                .ok_or("Selected expects a filter expression")?
                .stream();
            syn::parse::<syn::Expr>(expr.clone())
                .map_err(|_| "Selected expects a filter expression")?;
            bindings.push(format!("::nest_core::helpers::context_utils::native_enhancers::selected_filter({expr},{index})"));
        } else {
            values.push(arg);
        }
    }
    Ok(format!("vec![{}]", values.join(",")))
}
fn external_filter_argument(tokens: &[proc_macro::TokenTree]) -> Option<&[proc_macro::TokenTree]> {
    match tokens {
        [name, equals, expression @ ..] if ident(name, "external") && punct(equals, '=') => {
            Some(expression)
        }
        _ => None,
    }
}
fn enhancer_reference(
    kind: &str,
    method_name: Option<&str>,
    parameter: Option<usize>,
    expression: &str,
) -> ParseResult<String> {
    let subtype = match kind {
        "use_guards" | "guards" => "Guard",
        "use_pipes" | "pipes" => "Pipe",
        "use_interceptors" | "interceptors" => "Interceptor",
        "use_filters" | "filters" => "Filter",
        _ => return Err("invalid enhancer kind".into()),
    };
    let ts = tokens(
        expression
            .parse()
            .map_err(|_| "invalid enhancer reference")?,
    );
    let (token, name) = if ts.len() == 2 && (ident(&ts[0], "Di") || ident(&ts[0], "di")) {
        let ty = group(&ts[1], proc_macro::Delimiter::Parenthesis)
            .ok_or("Di expects a type")?
            .stream()
            .to_string();
        (
            format!("Some(InjectionToken::of::<{ty}>())"),
            format!("::std::any::type_name::<{ty}>().to_owned()"),
        )
    } else {
        ("None".to_owned(), "\"Function\".to_owned()".to_owned())
    };
    let method = method_name
        .map(|name| format!("Some({name:?}.to_owned())"))
        .unwrap_or_else(|| "None".into());
    Ok(format!(
        "::nest_core::interfaces::module_definition_interface::NativeEnhancerReference {{ parameter: {parameter:?}, token: {token}, name: {name}, method: {method}, subtype: ::nest_core::constants::EnhancerSubtype::{subtype} }}"
    ))
}
fn http_layer(
    lists: &[Vec<String>; 4],
    attrs: &[Attribute],
    registrations: &mut std::collections::BTreeSet<String>,
    method_name: Option<&str>,
    references: &mut Vec<String>,
) -> ParseResult<String> {
    let mut bindings = Vec::new();
    let target = (method_name, None);
    let guards = enhancer_list(
        &lists[0],
        attrs,
        "use_guards",
        target,
        registrations,
        &mut bindings,
        references,
    )?;
    let pipes = enhancer_list(
        &lists[1],
        attrs,
        "use_pipes",
        target,
        registrations,
        &mut bindings,
        references,
    )?;
    let interceptors = enhancer_list(
        &lists[2],
        attrs,
        "use_interceptors",
        target,
        registrations,
        &mut bindings,
        references,
    )?;
    let filters = enhancer_list(
        &lists[3],
        attrs,
        "use_filters",
        target,
        registrations,
        &mut bindings,
        references,
    )?;
    Ok(format!(
        "::nest_core::router::router_execution_context::NativeHttpEnhancers {{ guards: {guards}, pipes: {pipes}, interceptors: {interceptors}, filters: {filters}, bindings: vec![{}] }}",
        bindings.join(",")
    ))
}
fn http_factory(layer: &str) -> String {
    format!(
        "::std::sync::Arc::new(|__nest_module: &::nest_core::ModuleRef, __nest_host: &::nest_core::injector::instance_wrapper::InjectionToken| {{ let _ = (__nest_module, __nest_host); {layer} }}) as ::nest_core::interfaces::module_definition_interface::HttpEnhancerFactory"
    )
}
pub fn generate(
    options: &mut BTreeMap<String, Tokens>,
    methods: &[Method],
    registration_type: &RegistrationType,
) -> ParseResult<String> {
    let ty = &registration_type.ty;
    let paths = options
        .remove("path")
        .map(|t| string_or_list(&t))
        .transpose()?
        .unwrap_or_else(|| vec!["\"/\"".into()]);
    let version = options
        .remove("version")
        .map(|t| versions(&t))
        .transpose()?
        .unwrap_or_else(|| "None".into());
    let hosts = options
        .remove("host")
        .map(|t| string_or_list(&t))
        .transpose()?;
    let mounts_http = !paths.is_empty() && hosts.as_ref().is_none_or(|hosts| !hosts.is_empty());
    let host = hosts
        .as_ref()
        .and_then(|v| v.first())
        .map(|s| format!("Some(({s}).to_owned())"))
        .unwrap_or_else(|| "None".into());
    let host_matcher = options
        .remove("host_matcher")
        .map(|t| {
            syn::parse::<syn::Expr>(stream(&t))
                .map(|_| code(&t))
                .map_err(|e| format!("invalid host_matcher: {e}"))
        })
        .transpose()?;
    if hosts.is_some() && host_matcher.is_some() {
        return Err("host and host_matcher are mutually exclusive".into());
    }
    let host_matcher = host_matcher
        .map(|expr| format!("Some({expr})"))
        .unwrap_or_else(|| "None".into());
    let hosts = strings(hosts.as_deref().unwrap_or(&[]));
    let class_guards = take_list(options, "guards")?;
    let class_pipes = take_list(options, "pipes")?;
    let class_interceptors = take_list(options, "interceptors")?;
    let class_filters = take_list(options, "filters")?;
    let mut routes = Vec::new();
    let mut registrations = std::collections::BTreeSet::new();
    let mut layer_registrations = std::collections::BTreeSet::new();
    let mut references = Vec::new();
    let class_layer = http_layer(
        &[class_guards, class_pipes, class_interceptors, class_filters],
        &[],
        &mut layer_registrations,
        None,
        &mut references,
    )?;
    let mut method_factories = Vec::new();
    #[cfg(feature = "swagger-response-metadata")]
    let mut response_metadata = Vec::new();
    for method in methods {
        let http = method
            .attrs
            .iter()
            .filter(|a| VERBS.contains(&a.name.as_str()))
            .collect::<Vec<_>>();
        if http.is_empty() {
            if method.attrs.iter().any(|a| {
                !non_route_attribute(a)
                    && ROUTE_ATTRS.contains(&a.name.as_str())
                    && !matches!(
                        a.name.as_str(),
                        "use_guards" | "use_pipes" | "use_interceptors" | "use_filters"
                    )
            }) {
                return Err(format!(
                    "route metadata on {} needs an HTTP method attribute",
                    method.name
                ));
            }
            continue;
        }
        if http.len() != 1 {
            return Err("exactly one HTTP method attribute per route".into());
        }
        if !method.receiver {
            return Err("route methods must have &self receiver".into());
        }
        if attr_one(&method.attrs, "inject")?.is_some() {
            return Err("route cannot also be a constructor".into());
        }
        let http = http[0];
        let mut verb = match http.name.as_str() {
            "sse" | "request_mapping" => "GET".to_owned(),
            "move_route" => "MOVE".to_owned(),
            "query_route" => "QUERY".to_owned(),
            other => other.to_ascii_uppercase(),
        };
        let sse = http.name == "sse";
        let mut sse_limit = "None".to_owned();
        let redirect = attr_one(&method.attrs, "redirect")?.map(|a| {
            let parts=split(&a.args);
            if parts.len()>2 { return Err("redirect accepts a URL and optional status".to_owned()); }
            let url=parts.first().map(|part| literal(part)).transpose()?.unwrap_or_else(|| "\"\"".into());
            let status=if let Some(part)=parts.get(1) {
                let expression=code(part);
                if let Ok(status)=expression.parse::<u16>() {
                    if !(300..=399).contains(&status){return Err("redirect status must be 3xx".into());}
                    format!("Some({status})")
                } else {
                    syn::parse::<syn::Expr>(stream(part)).map_err(|_|"invalid redirect status expression")?;
                    format!("Some(const {{ let status: u16 = {expression}; assert!(status >= 300 && status <= 399, \"redirect status must be 3xx\"); status }})")
                }
            } else {"None".into()};
            Ok(format!("Some(::nest_core::common::Redirect({url}, {status}))"))
        }).transpose()?.unwrap_or_else(||"None".into());
        let render = attr_one(&method.attrs, "render")?
            .map(|a| literal(&a.args).map(|name| format!("Some(::nest_core::common::Render({name}))")))
            .transpose()?
            .unwrap_or_else(|| "None".into());
        let paths = if matches!(http.name.as_str(), "sse" | "request_mapping") {
            let mut opts = crate::parser::options(stream(&http.args), Some("path"))?;
            let limit = opts.remove("maxPendingDataLength");
            let snake_limit = opts.remove("max_pending_data_length");
            if limit.is_some() && snake_limit.is_some() {
                return Err("duplicate SSE limit".into());
            }
            if let Some(limit) = limit.or(snake_limit) {
                if !sse {
                    return Err("maxPendingDataLength requires Sse".into());
                }
                // A typed constant expression also accepts numeric literals,
                // underscores, arithmetic and associated constants.
                syn::parse::<syn::Expr>(stream(&limit))
                    .map_err(|_| "Sse limit must be a constant usize expression")?;
                let value = code(&limit);
                sse_limit = format!("Some(const {{ let limit: usize = {value}; limit }})");
            }
            if let Some(method) = opts.remove("method") {
                let name = code(&method);
                // Method is a token/identifier or ordinary string literal, not arbitrary code.
                let name = name.trim_matches('"').to_ascii_uppercase();
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
                {
                    return Err("invalid request method".into());
                }
                verb = name;
            }
            let paths = opts
                .remove("path")
                .map(|t| string_or_list(&t))
                .transpose()?
                .unwrap_or_else(|| vec!["\"\"".into()]);
            if !opts.is_empty() {
                return Err("unsupported RequestMapping/Sse option".into());
            }
            paths
        } else if http.args.is_empty() {
            vec!["\"\"".into()]
        } else {
            string_or_list(&http.args)?
        };
        let paths = if paths.is_empty() {
            // RequestMapping uses '/' when the provided path array is empty.
            vec!["\"\"".into()]
        } else {
            paths
        };
        // Legacy method decorators apply bottom-to-top: the topmost Version
        // replaces the metadata written by the inner ones. Parse every attribute
        // so a shadowed but malformed declaration is still diagnosed.
        let version = method
            .attrs
            .iter()
            .filter(|a| a.name == "version")
            .map(|a| versions(&a.args))
            .collect::<ParseResult<Vec<_>>>()?
            .into_iter()
            .next()
            .unwrap_or_else(|| "None".into());
        let status = attr_one(&method.attrs, "http_code")?
            .map(|a| {
                let expression = code(&a.args);
                if let Ok(n) = expression.parse::<u16>() {
                    if !(100..=599).contains(&n) {
                        return Err("http_code must be between 100 and 599");
                    }
                    return Ok(format!("Some({n})"));
                }
                syn::parse_str::<syn::Expr>(&expression).map_err(|_| "http_code requires a constant integer expression")?;
                Ok::<_, &str>(format!("Some(const {{ let status: u16 = {expression}; assert!(status >= 100 && status <= 599, \"http_code must be between 100 and 599\"); status }})"))
            })
            .transpose()?
            .unwrap_or_else(|| "None".into());
        let mut headers = vec![];
        // Nest's method decorators execute bottom-to-top. This also determines
        // which value wins for repeated headers of the same name.
        for a in method.attrs.iter().rev().filter(|a| a.name == "header") {
            let args = split(&a.args);
            if args.len() != 2 {
                return Err("header requires a name and a string or callback".into());
            }
            let name = literal(&args[0])?;
            let value = if args[1].len() >= 3
                && ident(&args[1][0], "callback")
                && punct(&args[1][1], '=')
            {
                let callback = &args[1][2..];
                syn::parse::<syn::Expr>(stream(callback))
                    .map_err(|e| format!("invalid header callback: {e}"))?;
                code(callback)
            } else if let Ok(value) = literal(&args[1]) {
                format!("|| ({value}).to_owned()")
            } else {
                // Direct callable expression, matching Header(name, () => value).
                syn::parse::<syn::Expr>(stream(&args[1]))
                    .map_err(|e| format!("invalid header callback: {e}"))?;
                let callback = code(&args[1]);
                format!("{{ let callback = {callback}; move || callback().to_owned() }}")
            };
            headers.push(format!("::nest_core::common::Header({name}, {value})"));
        }
        let mut bindings = vec![];
        let mut params = vec![];
        let mut custom_params = vec![];
        let mut custom_decorators = vec![];
        let mut schemas = vec![];
        let mut decoders = vec![];
        let mut validators = vec![];
        let mut validations = vec![];
        let mut owned_decoder = false;
        let mut extracts = vec![];
        let mut handles_response = false;
        let mut response_passthrough = false;
        for (i, p) in method.args.iter().enumerate() {
            let extraction = p
                .attrs
                .iter()
                .filter(|a| a.name != "use_pipes")
                .collect::<Vec<_>>();
            if extraction.len() != 1 {
                return Err(format!(
                    "parameter {i} of {} needs exactly one route parameter attribute",
                    method.name
                ));
            }
            let mut parameter = (*extraction[0]).clone();
            let a = &mut parameter;
            let kind = match a.name.as_str() {
                "param" => "Param",
                "query" => "Query",
                "body" => "Body",
                "headers" => "Headers",
                "req" => "Request",
                "res" => "Response",
                "next" => "Next",
                "sse_signal" => "SseSignal",
                "ip" => "Ip",
                "raw_body" => "RawBody",
                "cookies" => "Cookies",
                "signed_cookies" => "SignedCookies",
                "session" => "Session",
                "file" => "File",
                "files" => "Files",
                "host" => "Host",
                "custom" => "Custom",
                _ => return Err(format!("unsupported route parameter attribute {}", a.name)),
            };
            // ParameterDecoratorOptions from upstream. Retain all older syntax
            // and consume explicit options before the legacy data/JSON grammar.
            let pipeable = matches!(
                kind,
                "Param"
                    | "Query"
                    | "Body"
                    | "RawBody"
                    | "File"
                    | "Files"
                    | "Cookies"
                    | "SignedCookies"
                    | "Custom"
            );
            let mut schema = None;
            let mut option_pipes = Vec::new();
            let mut remaining = Vec::new();
            let mut arguments = Vec::new();
            for part in split(&a.args) {
                if let [one] = part.as_slice()
                    && let Some(object) = group(one, proc_macro::Delimiter::Brace)
                    && (pipeable || kind == "Response")
                {
                    arguments.extend(split(&tokens(object.stream())));
                } else {
                    arguments.push(part);
                }
            }
            for part in arguments {
                let option = part.len() >= 3 && (punct(&part[1], '=')
                    || (punct(&part[1], ':') && !punct(&part[2], ':')));
                if option && ident(&part[0], "schema") {
                    if !pipeable {
                        return Err("schema requires a pipeable route parameter".into());
                    }
                    if schema.is_some() {
                        return Err("duplicate parameter schema".into());
                    }
                    let expression = &part[2..];
                    syn::parse::<syn::Expr>(stream(expression))
                        .map_err(|e| format!("invalid parameter schema: {e}"))?;
                    schema = Some(code(expression));
                } else if option && ident(&part[0], "pipes") {
                    if !pipeable {
                        return Err("pipes require a pipeable route parameter".into());
                    }
                    let [value] = &part[2..] else {
                        return Err("parameter pipes must be a bracketed list".into());
                    };
                    let group = group(value, proc_macro::Delimiter::Bracket)
                        .ok_or("parameter pipes must be a bracketed list")?;
                    option_pipes.extend(
                        split_enhancers(&tokens(group.stream()))?
                            .iter()
                            .map(|entry| code(entry)),
                    );
                } else if pipeable && kind != "Custom" && !option
                    && literal(&part).is_err() && !matches!(code(&part).as_str(), "json" | "native")
                {
                    option_pipes.extend(split_enhancers(&part)?.iter().map(|entry| code(entry)));
                } else {
                    remaining.push(code(&part));
                }
            }
            a.args = tokens(
                remaining
                    .join(",")
                    .parse::<proc_macro::TokenStream>()
                    .map_err(|_| "invalid route parameter options")?,
            );
            if let Some(schema) = schema {
                schemas.push(format!("({i}, ::std::sync::Arc::new({schema}) as ::nest_core::injector::instance_wrapper::Instance)"));
            }
            let pass = if kind == "Response" {
                match a.args.as_slice() {
                    [] => false,
                    [name] if ident(name, "passthrough") => true,
                    [name, eq, value] if ident(name, "passthrough") && (punct(eq, '=') || punct(eq, ':')) => {
                        if ident(value, "true") {
                            true
                        } else if ident(value, "false") {
                            false
                        } else {
                            return Err("Response passthrough must be true or false".into());
                        }
                    }
                    _ => {
                        return Err(
                            "Response accepts only passthrough or passthrough = true/false".into(),
                        );
                    }
                }
            } else {
                false
            };
            if kind == "Response" && pass {
                response_passthrough = true;
            }
            if kind == "Next" || (kind == "Response" && !pass) {
                handles_response = true;
            }
            let parts = split(&a.args);
            let dto_kind = matches!(
                kind,
                "Body"
                    | "Query"
                    | "Param"
                    | "Headers"
                    | "Cookies"
                    | "SignedCookies"
                    | "Host"
                    | "Session"
                    | "File"
                    | "Files"
            );
            let native_mode = dto_kind && parts.first().is_some_and(|t| code(t) == "native");
            let json_mode = dto_kind && parts.first().is_some_and(|t| code(t) == "json");
            let next_control = kind == "Next" && code(&a.args) == "control";
            if kind == "SseSignal" && (!sse || !a.args.is_empty()) {
                return Err("SseSignal requires an SSE route and takes no arguments".into());
            }
            let data = if next_control {
                "Some(\"control\".to_owned())".into()
            } else if json_mode || native_mode {
                if parts.len() > 2 || (parts.len() == 2 && matches!(kind, "Session")) {
                    return Err(
                        "json decoding accepts one optional key for keyed parameters only".into(),
                    );
                }
                parts
                    .get(1)
                    .map(|t| literal(t).map(|v| format!("Some(({v}).to_owned())")))
                    .transpose()?
                    .unwrap_or_else(|| "None".into())
            } else if kind == "Custom" {
                let parts = split(&a.args);
                if parts.is_empty() || parts.len() > 2 {
                    return Err(
                        "Custom requires a factory and optional string or data = expression".into(),
                    );
                }
                let factory = code(&parts[0]);
                // A reusable createParamDecorator descriptor can apply its
                // registration-time metadata callbacks after the base route is built.
                if parts[0].len() >= 3
                    && ident(&parts[0][0], "decorator")
                    && punct(&parts[0][1], '=')
                {
                    let expr = &parts[0][2..];
                    syn::parse::<syn::Expr>(stream(expr))
                        .map_err(|e| format!("invalid Custom decorator expression: {e}"))?;
                    custom_decorators.push(format!("({}).apply(&mut metadata, {i});", code(expr)));
                    if let Some(data) = parts.get(1) {
                        format!("Some(({}).to_owned())", literal(data)?)
                    } else {
                        "None".into()
                    }
                } else if let Some(data) = parts.get(1).filter(|data| {
                    data.len() >= 3 && ident(&data[0], "data") && punct(&data[1], '=')
                }) {
                    let expr = &data[2..];
                    syn::parse::<syn::Expr>(stream(expr))
                        .map_err(|e| format!("invalid Custom data expression: {e}"))?;
                    custom_params.push(format!("({i}, ::nest_core::helpers::context_utils::customParamWithData({}, {factory}))", code(expr)));
                    "None".into()
                } else {
                    custom_params.push(format!("({i}, {factory})"));
                    if let Some(data) = parts.get(1) {
                        format!("Some(({}).to_owned())", literal(data)?)
                    } else {
                        "None".into()
                    }
                }
            } else if a.args.is_empty() || kind == "Response" {
                "None".into()
            } else {
                if !matches!(
                    kind,
                    "Param"
                        | "Query"
                        | "Body"
                        | "Headers"
                        | "Cookies"
                        | "SignedCookies"
                        | "Host"
                        | "File"
                        | "Files"
                ) {
                    return Err(format!("{} does not accept a key", a.name));
                }
                format!("Some(({}).to_owned())", literal(&a.args)?)
            };
            let option = wrapped_type(&p.ty, "Option");
            let inner = wrapped_type(option.as_deref().unwrap_or(&p.ty), "Arc");
            let argument_type = code(inner.as_deref().or(option.as_deref()).unwrap_or(&p.ty));
            let json_wrapper = wrapped_type(
                inner.as_deref().or(option.as_deref()).unwrap_or(&p.ty),
                "Json",
            );
            let bind_dto = !native_mode && matches!(kind, "Body" | "Query" | "Param");
            let auto = cfg!(feature = "typed-http-binding") && bind_dto;
            let legacy_dto = !cfg!(feature = "typed-http-binding") && bind_dto
                && (argument_type.ends_with("Dto") || argument_type.ends_with("DTO"));
            let validation_type = json_wrapper.as_ref().map_or_else(|| argument_type.clone(), |wrapped| code(wrapped));
            if auto {
                let optional = option.is_some();
                validations.push(format!(r#"{{ use ::nest_core::helpers::json_value::AutoRouteValidation as _;
                    (&&::nest_core::helpers::json_value::AutoRouteArgument::<{validation_type}>(::std::marker::PhantomData))
                        .validation({optional}).map(|hint| ({i}, hint))
                }}"#));
            }
            let conversion = if kind == "Next" {
                if option.is_some() || (!a.args.is_empty() && !next_control) {
                    return Err(
                        "Next accepts NextCallback, or Next(control) accepts NextControl".into(),
                    );
                }
                let ty = if next_control {
                    "NextControl"
                } else {
                    "NextCallback"
                };
                format!(
                    "(*nativeRouteArgument::<::nest_core::router::route_params_factory::{ty}>(__nest_args[{i}].clone(), {i})?).clone()"
                )
            } else if legacy_dto || json_mode || json_wrapper.is_some() {
                if !dto_kind || (json_mode && json_wrapper.is_some()) {
                    return Err("use a value parameter with json for an owned/Arc DTO, or Json<T> without json".into());
                }
                let decoder = match (option.is_some(), json_wrapper.is_some()) {
                    (false, false) => "decodeJson",
                    (true, false) => "decodeOptionalJson",
                    (false, true) => "decodeJsonWrapper",
                    (true, true) => "decodeOptionalJsonWrapper",
                };
                let decoded_type = json_wrapper
                    .as_ref()
                    .map_or_else(|| argument_type.clone(), |wrapped| code(wrapped));
                decoders.push(format!("({i}, ::nest_core::helpers::json_value::{decoder}::<{decoded_type}> as ::nest_core::router::router_execution_context::ParamDecoder)"));
                if inner.is_some() {
                    let extract = if option.is_some() {
                        "nativeOptionalRouteArgument"
                    } else {
                        "nativeRouteArgument"
                    };
                    format!("{extract}::<{argument_type}>(__nest_args[{i}].clone(), {i})?")
                } else {
                    owned_decoder = true;
                    let extract = if option.is_some() {
                        "takeOptionalDecoded"
                    } else {
                        "takeDecoded"
                    };
                    format!(
                        "::nest_core::helpers::json_value::{extract}::<{argument_type}>(&mut __nest_args, {i})?"
                    )
                }
            } else if auto {
                let marker = format!("::nest_core::helpers::json_value::AutoRouteArgument::<{argument_type}>(::std::marker::PhantomData)");
                let optional = option.is_some();
                validators.push(format!("({i}, (|value| {{ use ::nest_core::helpers::json_value::AutoRouteDecode as _; (&&{marker}).decode(value, {optional}) }}) as ::nest_core::router::router_execution_context::ParamDecoder)"));
                if inner.is_some() {
                    let extract = if optional { "nativeOptionalRouteArgument" } else { "nativeRouteArgument" };
                    format!("{extract}::<{argument_type}>(__nest_args[{i}].clone(), {i})?")
                } else {
                    owned_decoder = true;
                    let extract = if optional { "take_optional" } else { "take" };
                    format!("{{ use ::nest_core::helpers::json_value::AutoRouteTake as _; (&&{marker}).{extract}(&mut __nest_args, {i})? }}")
                }
            } else {
                // Client-derived values are checked before the application handler
                // starts. Request/response handles and custom factories keep their
                // existing programming-error semantics.
                if dto_kind || matches!(kind, "RawBody" | "Ip") {
                    let validator = if option.is_some() {
                        "validateOptionalNativeRouteArgument"
                    } else {
                        "validateNativeRouteArgument"
                    };
                    validators.push(format!("({i}, ::nest_core::router::router_execution_context::{validator}::<{argument_type}> as ::nest_core::router::router_execution_context::ParamDecoder)"));
                }
                match (option.is_some(), inner.is_some()) {
                    (false, true) => format!(
                        "nativeRouteArgument::<{argument_type}>(__nest_args[{i}].clone(), {i})?"
                    ),
                    (false, false) => format!(
                        "(*nativeRouteArgument::<{argument_type}>(__nest_args[{i}].clone(), {i})?).clone()"
                    ),
                    (true, true) => format!(
                        "nativeOptionalRouteArgument::<{argument_type}>(__nest_args[{i}].clone(), {i})?"
                    ),
                    (true, false) => format!(
                        "nativeOptionalRouteArgument::<{argument_type}>(__nest_args[{i}].clone(), {i})?.map(|v|(*v).clone())"
                    ),
                }
            };
            let previous_bindings = bindings.len();
            let param_pipes = enhancer_list(
                &option_pipes,
                &p.attrs,
                "use_pipes",
                (Some(&method.name), Some(i)),
                &mut registrations,
                &mut bindings,
                &mut references,
            )?;
            if (param_pipes != "vec![]" || bindings.len() != previous_bindings)
                && !matches!(
                    kind,
                    "Param"
                        | "Query"
                        | "Body"
                        | "RawBody"
                        | "File"
                        | "Files"
                        | "Cookies"
                        | "SignedCookies"
                        | "Custom"
                )
            {
                return Err("pipes are not supported for this parameter kind".into());
            }
            // ResponseRef is Arc<Mutex<HttpResponse>> erased in the existing route
            // factory as the Mutex itself; explicit Arc type or ResponseRef alias.
            let conversion = if kind == "Response" {
                "__nest_response.clone()".to_owned()
            } else {
                conversion
            };
            let argument_type = if kind == "Next" {
                format!(
                    "::nest_core::router::route_params_factory::{}",
                    if next_control {
                        "NextControl"
                    } else {
                        "NextCallback"
                    }
                )
            } else {
                argument_type
            };
            let param = match kind {
                "File" => "UploadedFile",
                "Files" => "UploadedFiles",
                "Host" => "HostParam",
                other => other,
            };
            let make = if matches!(kind, "Custom" | "SseSignal") {
                format!("::nest_core::common::decorators::http::createPipesRouteParamDecorator(RouteParamtypes::{kind}, {i}, {data}, {param_pipes})")
            } else {
                format!("::nest_core::common::decorators::http::{param}({i}, {data}, {param_pipes})")
            };
            let metatype = if auto && json_wrapper.is_some() { validation_type } else { argument_type };
            params.push(format!("ParamProperties {{ metatype: Some(::std::any::TypeId::of::<{metatype}>()), ..{make} }}"));
            extracts.push(conversion);
        }
        let name = &method.name;
        #[cfg(feature = "swagger-response-metadata")]
        if let Some(returns) = method.return_type.as_ref().filter(|_| {
            mounts_http && !sse && !handles_response && redirect == "None" && render == "None"
        }) {
            let returns = code(returns);
            response_metadata.push(format!(r#"::nest_core::interfaces::module_definition_interface::NativeMetadataEntry {{
                key: "nest:swaggerResponseTypeName".to_owned(),
                method: Some({name:?}.to_owned()),
                value: ::nest_core::common::MetadataValue::String(::std::any::type_name::<{returns}>().to_owned())
            }}"#));
        }
        let invocation = format!(
            "{}{}",
            registration_type.receiver_call(&method.call_name, "&*controller", &extracts.join(",")),
            if method.asynchronous { ".await" } else { "" }
        );
        let method_layer = http_layer(
            &[vec![], vec![], vec![], vec![]],
            &method.attrs,
            &mut layer_registrations,
            Some(name),
            &mut references,
        )?;
        method_factories.push(format!(
            "({name:?}.to_owned(), {})",
            http_factory(&method_layer)
        ));
        handles_response &= !response_passthrough;
        let prepare_args = if owned_decoder {
            "let mut __nest_args = __nest_args;"
        } else {
            ""
        };
        let validation_metadata = if validations.is_empty() {
            String::new()
        } else {
            format!("metadata.parameterValidation = [{validations}].into_iter().flatten().collect();",
                validations = validations.join(","))
        };
        routes.push(format!(r#"{{
            let module = __nest_module.clone();
            let mut metadata = HandlerMetadata::new({name:?}, ::std::sync::Arc::new(move |_, __nest_response, context, __nest_args| {{
                let module = module.clone();
                Box::pin(async move {{
                    let controller = module.resolveController(&InjectionToken::of::<{ty}>(), &context).await?
                        .downcast::<{ty}>().map_err(|_| "controller type mismatch".to_owned())?;
                    {prepare_args}
                    IntoNativeResponse::into_native_response({invocation})
                }})
            }}));
            metadata.controller = Some(::std::any::TypeId::of::<{ty}>());
            metadata.hostMatcher = __nest_host_matcher.clone();
            metadata.params = vec![{params}];
            metadata.customParams = ::std::collections::BTreeMap::from([{custom_params}]);
            metadata.parameterSchemas = ::std::collections::BTreeMap::from([{schemas}]);
            metadata.parameterDecoders = ::std::collections::BTreeMap::from([{decoders}]);
            metadata.parameterValidators = ::std::collections::BTreeMap::from([{validators}]);
            {validation_metadata}
            metadata.status = ({status}).map(::nest_core::common::HttpCode);
            metadata.headers = vec![{headers}];
            metadata.responseHandled = {handles_response};
            metadata.responsePassthrough = {response_passthrough};
            metadata.enhancerBindings = vec![{bindings}];
            let mut filters = vec![];
            metadata.setNativeEnhancerLayers({class_layer}, {method_layer}, &mut filters);
            metadata.redirect = {redirect}; metadata.renderTemplate = {render}; metadata.sse = {sse};
            let paths = vec![{paths}];
            let mapping = if {sse} {{
                let stream = ::nest_core::common::SseWithMethod(paths, Some({verb:?}), {sse_limit});
                metadata.sseMaxPendingDataLength = stream.maxPendingDataLength;
                stream.route
            }} else {{
                ::nest_core::common::RequestMapping(paths, Some({verb:?}))
            }};
            {custom_decorators}
            RouteDefinition {{ path: mapping.path, requestMethod: mapping.method, targetCallback: metadata, methodName: {name:?}.to_owned(), version: {version}, filters }}
        }}"#,bindings=bindings.join(","),params=params.join(","),custom_params=custom_params.join(","),custom_decorators=custom_decorators.join("\n"),schemas=schemas.join(","),decoders=decoders.join(","),validators=validators.join(","),headers=headers.join(","),paths=strings(&paths)));
    }
    registrations.extend(layer_registrations.iter().cloned());
    let layer_registrations = layer_registrations.iter().map(|ty|format!("<{ty} as ::nest_core::interfaces::module_definition_interface::NativeInjectable>::provider()")).collect::<Vec<_>>().join(",");
    let class_factory = http_factory(&class_layer);
    let (crud_metadata, crud_routes) = if let Some(resource) = options.remove("crud").filter(|_| mounts_http) {
        let resource = code(&resource);
        (
            format!("let provider = provider.with_metadata(({resource}).metadata());"),
            format!(r#"
                let mut base = ({resource}).routes(__nest_module.clone(), {class_layer});
                base.retain(|route| !declared.iter().any(|m| m.methodName == route.methodName));
                for route in &mut base {{
                    route.targetCallback.hostMatcher = __nest_host_matcher.clone();
                }}
                declared.extend(base);
            "#),
        )
    } else {
        (String::new(), String::new())
    };
    let method_factories = method_factories.join(",");
    let references = references.join(",");
    #[cfg(feature = "swagger-response-metadata")]
    let response_metadata = format!(
        "let provider = provider.with_metadata(vec![{}]);",
        response_metadata.join(",")
    );
    #[cfg(not(feature = "swagger-response-metadata"))]
    let response_metadata = "";
    Ok(format!(
        r#"
        {crud_metadata}
        {response_metadata}
        let provider = provider.with_enhancer_references(vec![{references}]);
        let provider = provider.with_http_enhancers(::nest_core::interfaces::module_definition_interface::NativeHttpEnhancerMetadata {{ registrations: vec![{layer_registrations}], class: {class_factory}, methods: ::std::collections::BTreeMap::from([{method_factories}]) }});
        let provider = provider.with_controller(::nest_core::interfaces::module_definition_interface::NativeControllerMetadata {{
            enhancers: vec![{registrations}], paths: vec![{paths}], version: {version}, host: {host}, hosts: vec![{hosts}], routes: |__nest_module| {{
                use ::nest_core::router::paths_explorer::RouteDefinition;
                use ::nest_core::router::router_execution_context::{{HandlerMetadata, ParamProperties, IntoNativeResponse, nativeRouteArgument, nativeOptionalRouteArgument}};
                use ::nest_core::pipes::params_token_factory::RouteParamtypes;
                let __nest_host = InjectionToken::of::<{ty}>();
                let __nest_host_matcher: Option<::nest_core::HostMatcher> = {host_matcher};
                #[allow(unused_mut)]
                let mut declared: Vec<RouteDefinition> = vec![{routes}];
                {crud_routes}
                declared
            }},
        }});
    "#,
        paths = strings(&paths),
        // An explicitly empty path or host list leaves the controller
        // available in DI and external transports without mounting HTTP routes.
        routes = if mounts_http { routes.join(",") } else { String::new() },
        registrations = registrations.iter().map(|ty|format!("<{ty} as ::nest_core::interfaces::module_definition_interface::NativeInjectable>::provider()")).collect::<Vec<_>>().join(",")
    ))
}

/// Non-HTTP enhancer and custom parameter metadata. A platform still owns the
/// callback and its ordinary RPC/WS parameter factory.
pub fn generate_external(
    options: &mut BTreeMap<String, Tokens>,
    methods: &[Method],
) -> ParseResult<String> {
    generate_external_for(options, methods, false, &Default::default())
}

/// Guards, pipes and interceptors share an ABI across transports, including
/// a method also registered as an HTTP route. HTTP response filters and ordinary
/// HTTP argument extractors are not implicitly called by external transports.
pub(crate) fn generate_external_for(
    options: &mut BTreeMap<String, Tokens>,
    methods: &[Method],
    controller: bool,
    shared_class: &std::collections::BTreeSet<String>,
) -> ParseResult<String> {
    let kinds = [
        ("guards", "use_guards", "guard"),
        ("pipes", "use_pipes", "pipe"),
        ("interceptors", "use_interceptors", "interceptor"),
        ("filters", "use_filters", "filter"),
    ];
    let mut registrations = std::collections::BTreeSet::new();
    let mut references = Vec::new();
    fn factory(
        lists: Vec<(&str, &str, Vec<String>)>,
        registrations: &mut std::collections::BTreeSet<String>,
        method: Option<&str>,
        references: &mut Vec<String>,
        already_recorded: impl Fn(&str) -> bool,
    ) -> ParseResult<String> {
        let mut fields = Vec::new();
        for (field, binder, list) in lists {
            let mut values = Vec::new();
            for expression in list {
                let ts = tokens(
                    expression
                        .parse()
                        .map_err(|_| "invalid external enhancer expression")?,
                );
                if field == "guards" {
                    let refs = (!already_recorded(field)).then_some(&mut *references);
                    if let Some(call) = guard_composition(&ts, registrations, refs, method)? {
                        values.push(call);
                        continue;
                    }
                }
                if !already_recorded(field) {
                    references.push(enhancer_reference(field, method, None, &expression)?);
                }
                let is_di = ts.len() == 2 && (ident(&ts[0], "Di") || ident(&ts[0], "di"));
                let value = if is_di {
                    let ty = group(&ts[1], proc_macro::Delimiter::Parenthesis)
                        .ok_or("Di expects a type")?
                        .stream();
                    syn::parse::<syn::Type>(ty.clone())
                        .map_err(|_| "Di expects a valid enhancer type")?;
                    let ty = ty.to_string();
                    registrations.insert(ty.clone());
                    format!(
                        "::nest_core::helpers::external_context_creator::native_external_enhancers::{binder}::<{ty}>(module.clone(), host.clone(), context.clone())"
                    )
                } else {
                    syn::parse::<syn::Expr>(stream(&ts))
                        .map_err(|_| "invalid external enhancer expression")?;
                    expression
                };
                if field == "filters" {
                    // A DI filter that is not initialized is absent, not a
                    // matching filter that fails when an exception is raised.
                    // Enumerate only the surviving ordered filter entries.
                    values.push(if is_di { value } else {
                        format!("Some(::std::convert::Into::<::nest_core::SelectedExternalFilter>::into({value}))")
                    });
                } else {
                    values.push(value);
                }
            }
            if field == "filters" {
                fields.push("filters: vec![]".into());
                fields.push(if values.is_empty() {
                    "selectedFilters: vec![]".into()
                } else {
                    format!(
                        "selectedFilters: vec![{}].into_iter().flatten().enumerate().collect()",
                        values.join(",")
                    )
                });
            } else {
                fields.push(format!("{field}: vec![{}]", values.join(",")));
            }
        }
        Ok(format!(
            "::std::sync::Arc::new(|module: &::nest_core::ModuleRef, host: &::nest_core::injector::instance_wrapper::InjectionToken, context: &::nest_core::injector::instance_wrapper::ContextId| {{ let _ = (module, host, context); ::nest_core::ExternalEnhancers {{ {} }} }}) as ::nest_core::helpers::external_context_creator::ExternalEnhancerFactory",
            fields.join(",")
        ))
    }
    let mut class = Vec::new();
    let mut present = false;
    for (field, _, binder) in kinds {
        let list = take_list(options, field)?;
        present |= !list.is_empty();
        class.push((field, binder, list));
    }
    let class = factory(class, &mut registrations, None, &mut references, |field| {
        shared_class.contains(field)
    })?;
    let mut entries = Vec::new();
    let mut parameter_entries = Vec::new();
    for method in methods {
        let is_http = controller
            && method
                .attrs
                .iter()
                .any(|a| VERBS.contains(&a.name.as_str()));
        let mut lists = Vec::new();
        let mut decorated = false;
        for (field, attr, binder) in kinds {
            let mut values = Vec::new();
            for a in method.attrs.iter().rev().filter(|a| a.name == attr) {
                for argument in split_enhancers(&a.args)? {
                    if field == "filters" {
                        if let Some(external) = external_filter_argument(&argument) {
                            values.push(code(external));
                            continue;
                        }
                        if is_http {
                            continue;
                        }
                    }
                    values.push(code(&argument));
                }
            }
            decorated |= !values.is_empty();
            lists.push((field, binder, values));
        }
        let has_parameters = method
            .args
            .iter()
            .any(|p| p.attrs.iter().any(|a| a.name == "custom"));
        if !decorated && !has_parameters {
            continue;
        }
        if !method.receiver
            || method
                .attrs
                .iter()
                .any(|a| a.name == "inject" || HOOK_ATTRS.contains(&a.name.as_str()))
        {
            return Err("external enhancer requires a standalone &self handler".into());
        }
        let name = &method.name;
        if has_parameters {
            if let Some(params) =
                external_parameter_factory(method, is_http, &mut registrations, &mut references)?
            {
                parameter_entries.push(format!("({name:?}.to_owned(), {params})"));
            }
        } else if !is_http && method.args.iter().any(|p| !p.attrs.is_empty()) {
            return Err("external transport owns non-custom parameter extraction; use ExternalContextDefinition parameters".into());
        }
        if decorated {
            let descriptor = factory(
                lists,
                &mut registrations,
                Some(name),
                &mut references,
                |field| is_http && field != "filters",
            )?;
            entries.push(format!("({name:?}.to_owned(), {descriptor})"));
        }
    }
    if !present && entries.is_empty() && parameter_entries.is_empty() {
        return Ok(String::new());
    }
    let registrations = registrations.iter().map(|ty| format!("<{ty} as ::nest_core::interfaces::module_definition_interface::NativeInjectable>::provider()")).collect::<Vec<_>>().join(",");
    let references = references.join(",");
    Ok(format!(
        "let provider = provider.with_enhancer_references(vec![{references}]).with_external_enhancers(::nest_core::NativeExternalEnhancerMetadata {{ registrations: vec![{registrations}], class: {class}, methods: ::std::collections::BTreeMap::from([{}]), parameters: ::std::collections::BTreeMap::from([{}]) }});",
        entries.join(","),
        parameter_entries.join(",")
    ))
}

/// Build Custom parameter factories for external methods without pretending
/// RPC/WS arguments are HTTP requests. DI pipes use the existing host binding.
fn external_parameter_factory(
    method: &Method,
    shared_only: bool,
    registrations: &mut std::collections::BTreeSet<String>,
    references: &mut Vec<String>,
) -> ParseResult<Option<String>> {
    let mut statements = Vec::new();
    for (index, param) in method.args.iter().enumerate() {
        if param.attrs.is_empty() {
            continue;
        } // explicitly supplied by platform
        let Some(custom) = attr_one(&param.attrs, "custom")? else {
            if shared_only {
                continue;
            }
            return Err("external parameter decorators require Custom".into());
        };
        if param
            .attrs
            .iter()
            .any(|a| !matches!(a.name.as_str(), "custom" | "use_pipes"))
        {
            return Err("external custom parameters accept Custom and UsePipes".into());
        }
        let mut arguments = Vec::new();
        let mut pipes = Vec::new();
        let mut schema = "None".to_owned();
        for part in split(&custom.args) {
            if part.len() >= 3 && ident(&part[0], "schema") && punct(&part[1], '=') {
                if schema != "None" {
                    return Err("duplicate external parameter schema".into());
                }
                let expression = &part[2..];
                syn::parse::<syn::Expr>(stream(expression))
                    .map_err(|_| "invalid external parameter schema")?;
                schema = format!(
                    "Some(::std::sync::Arc::new({}) as ::nest_core::injector::instance_wrapper::Instance)",
                    code(expression)
                );
            } else if part.len() >= 3 && ident(&part[0], "pipes") && punct(&part[1], '=') {
                let [value] = &part[2..] else {
                    return Err("parameter pipes must be a bracketed list".into());
                };
                let group = group(value, proc_macro::Delimiter::Bracket)
                    .ok_or("parameter pipes must be a bracketed list")?;
                pipes.extend(
                    split_enhancers(&tokens(group.stream()))?
                        .iter()
                        .map(|entry| code(entry)),
                );
            } else {
                arguments.push(part);
            }
        }
        for attr in param.attrs.iter().rev().filter(|a| a.name == "use_pipes") {
            pipes.extend(split_enhancers(&attr.args)?.iter().map(|entry| code(entry)));
        }
        if arguments.is_empty() || arguments.len() > 2 {
            return Err("Custom requires a factory and optional data".into());
        }
        let first = &arguments[0];
        let descriptor = first.len() >= 3 && ident(&first[0], "decorator") && punct(&first[1], '=');
        if shared_only && !descriptor {
            continue;
        }
        let mut bindings = Vec::new();
        for expression in pipes {
            if !shared_only {
                references.push(enhancer_reference(
                    "use_pipes",
                    Some(&method.name),
                    Some(index),
                    &expression,
                )?);
            }
            let ts = tokens(
                expression
                    .parse()
                    .map_err(|_| "invalid external parameter pipe")?,
            );
            if ts.len() == 2 && (ident(&ts[0], "Di") || ident(&ts[0], "di")) {
                let ty = group(&ts[1], proc_macro::Delimiter::Parenthesis)
                    .ok_or("Di expects a type")?
                    .stream();
                syn::parse::<syn::Type>(ty.clone()).map_err(|_| "Di expects a valid pipe type")?;
                let ty = ty.to_string();
                registrations.insert(ty.clone());
                bindings.push(format!("::nest_core::helpers::external_context_creator::native_external_enhancers::pipe::<{ty}>(module.clone(), host.clone(), context.clone())"));
            } else {
                syn::parse::<syn::Expr>(stream(&ts))
                    .map_err(|_| "invalid external parameter pipe expression")?;
                bindings.push(expression);
            }
        }
        let expression = if descriptor {
            &first[2..]
        } else {
            first.as_slice()
        };
        syn::parse::<syn::Expr>(stream(expression))
            .map_err(|_| "invalid external Custom expression")?;
        let mut insert = format!("parameters.insert({index}, parameter);");
        let mut data = "None".to_owned();
        let factory = if descriptor {
            let decorator = code(expression);
            insert = if shared_only {
                format!("if ({decorator}).apply_if_shared_external(&mut parameter)? {{ {insert} }}")
            } else {
                format!("({decorator}).applyExternal(&mut parameter)?; {insert}")
            };
            if let Some(value) = arguments.get(1) {
                data = format!("Some(({}).to_owned())", literal(value)?);
            }
            "None".to_owned()
        } else if let Some(value) = arguments
            .get(1)
            .filter(|v| v.len() >= 3 && ident(&v[0], "data") && punct(&v[1], '='))
        {
            syn::parse::<syn::Expr>(stream(&value[2..]))
                .map_err(|_| "invalid external Custom data expression")?;
            format!(
                "Some(::nest_core::customParamWithData({}, {}))",
                code(&value[2..]),
                code(expression)
            )
        } else {
            if let Some(value) = arguments.get(1) {
                data = format!("Some(({}).to_owned())", literal(value)?);
            }
            format!("Some({})", code(expression))
        };
        let optional = wrapped_type(&param.ty, "Option");
        let inner = optional.as_ref().unwrap_or(&param.ty);
        let ty = wrapped_type(inner, "Arc").unwrap_or_else(|| inner.clone());
        let ty = code(&ty);
        let bindings = bindings.join(",");
        statements.push(format!(r#"{{ let mut parameter = ::nest_core::helpers::interfaces::ParamMetadata {{ index: {index}, kind: ::nest_core::pipes::params_token_factory::RouteParamtypes::Custom, data: {data}, metatype: Some(::std::any::TypeId::of::<{ty}>()), pipes: vec![{bindings}], schema: {schema}, factory: {factory} }}; {insert} }}"#));
    }
    if statements.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "::std::sync::Arc::new(|module: &::nest_core::ModuleRef, host: &::nest_core::injector::instance_wrapper::InjectionToken, context: &::nest_core::injector::instance_wrapper::ContextId| {{ let _ = (module, host, context); let mut parameters = ::std::collections::BTreeMap::<usize, _>::new(); {} Ok(parameters) }}) as ::nest_core::ExternalParameterFactory",
        statements.join("\n")
    )))
}
