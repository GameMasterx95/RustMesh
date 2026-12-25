//! Use these through `rustmesh_sdk`.
use proc_macro::TokenStream;
use quote::quote;
use syn::{
    Error, Expr, ExprLit, Ident, ItemFn, ItemImpl, Lit, LitInt, LitStr, Token,
    parse::{Parse, ParseStream},
    parse_macro_input,
    spanned::Spanned,
};

fn fail(at: impl Spanned, message: &str) -> TokenStream {
    Error::new(at.span(), message).into_compile_error().into()
}

/// Lets games call this function: `fn name(ctx: &Ctx, request: T) -> Result<R>`.
#[proc_macro_attribute]
pub fn rpc(_: TokenStream, item: TokenStream) -> TokenStream {
    let f = parse_macro_input!(item as ItemFn);
    if f.sig.inputs.len() != 2 {
        return fail(&f.sig, "expected `fn name(ctx: &Ctx, request: T) -> Result<R>`");
    }
    let (name, text) = (&f.sig.ident, f.sig.ident.to_string());
    quote! {
        #f
        ::rustmesh_sdk::__private::inventory::submit! {
            ::rustmesh_sdk::__private::Rpc {
                name: #text,
                run: |ctx, body| {
                    let request = ::rustmesh_sdk::__private::request(body)?;
                    ::rustmesh_sdk::__private::reply(&#name(ctx, request)?)
                },
            }
        }
    }
    .into()
}

/// Runs at a moment of the server's work. The name of the function says which one:
/// `before_register`, `after_login` or `before_save`.
#[proc_macro_attribute]
pub fn hook(_: TokenStream, item: TokenStream) -> TokenStream {
    let f = parse_macro_input!(item as ItemFn);
    let (name, text) = (&f.sig.ident, f.sig.ident.to_string());
    if !["before_register", "after_login", "before_save"].contains(&text.as_str()) {
        return fail(name, "hooks are named before_register, after_login or before_save");
    }
    quote! {
        #f
        ::rustmesh_sdk::__private::inventory::submit! {
            ::rustmesh_sdk::__private::Hook {
                name: #text,
                run: |ctx, body| {
                    let mut event = ::rustmesh_sdk::__private::request(body)?;
                    #name(ctx, &mut event)?;
                    ::rustmesh_sdk::__private::reply(&event)
                },
            }
        }
    }
    .into()
}

struct RoomArgs {
    kind: LitStr,
    tick_rate: u16,
}

impl Parse for RoomArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let kind = input.parse()?;
        let mut tick_rate = 0;
        while input.parse::<Option<Token![,]>>()?.is_some() && !input.is_empty() {
            let name: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            if name != "tick_rate" {
                return Err(Error::new(name.span(), "the only option is tick_rate"));
            }
            let value: LitInt = input.parse()?;
            tick_rate = value.base10_parse()?;
            if tick_rate > 60 {
                return Err(Error::new(value.span(), "tick_rate goes from 0 to 60"));
            }
        }
        Ok(Self { kind, tick_rate })
    }
}

/// Registers a kind of room: `#[room("arena", tick_rate = 20)] impl Room for Arena { … }`.
/// Without `tick_rate`, `on_tick` never runs.
#[proc_macro_attribute]
pub fn room(args: TokenStream, item: TokenStream) -> TokenStream {
    // A clearer message than the parser's for `#[room]` alone.
    if args.is_empty() {
        return fail(proc_macro2::Span::call_site(), "name the kind of room: #[room(\"arena\")]");
    }
    let expr: Result<Expr, _> = syn::parse(args.clone());
    if let Ok(Expr::Lit(ExprLit { lit, .. })) = &expr
        && !matches!(lit, Lit::Str(_))
    {
        return fail(lit, "the kind of room is a text");
    }
    let RoomArgs { kind, tick_rate } = parse_macro_input!(args as RoomArgs);
    let block = parse_macro_input!(item as ItemImpl);
    let ty = &block.self_ty;
    quote! {
        #block
        ::rustmesh_sdk::__private::inventory::submit! {
            ::rustmesh_sdk::__private::RoomKind {
                kind: #kind,
                tick_rate: #tick_rate,
                create: |ctx, options| {
                    let room = <#ty as ::rustmesh_sdk::Room>::create(ctx, options)?;
                    Ok(::std::boxed::Box::new(room))
                },
            }
        }
    }
    .into()
}
