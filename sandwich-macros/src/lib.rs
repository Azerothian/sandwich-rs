//! The `#[slice]` attribute macro for [sandwich](../sandwich).
//!
//! Put it on an inherent `impl` block of a slice type. It keeps the block as
//! written and generates the `impl sandwich::Slice` for it: `name` from the
//! arguments, and a `register` that declares the dependencies, crumb rules
//! and every `#[on(KEY)]` handler.
//!
//! ```ignore
//! use std::sync::Arc;
//! use sandwich::{events, slice, Dep, Error};
//!
//! pub struct Greeter;
//!
//! #[slice(name = "greeter", depends(Users), allow(GREET))]
//! impl Greeter {
//!     #[on(events::READY)]                       // a signal: inject what you need
//!     async fn ready(self: Arc<Self>, users: Dep<Users>) -> Result<(), Error> { Ok(()) }
//!
//!     #[on(GREET)]                               // an event: the previous value last
//!     async fn greet(self: Arc<Self>, prev: String) -> Result<String, Error> {
//!         Ok(format!("{prev}!"))
//!     }
//! }
//! ```
//!
//! # Arguments
//!
//! - `name = EXPR` (required): the slice name, any `&str` expression.
//! - `depends(..)` (repeatable): each item becomes a `Dependency`.
//!   - a string literal, `"x"`, is a dependency by name;
//!   - a type, `Users` or `AxumSlice<Health>`, is a typed dependency,
//!     `Dependency::slice::<Users>()`;
//!   - a call starting with `on(..)`, `on_name(..)`, `rules()`, `one_of(..)`,
//!     `name(..)` or `slice::<T>()` is a `Dependency` builder;
//!   - anything else must convert into a `Dependency`.
//! - `allow(KEY, ..)` / `ignore(KEY, ..)` (repeatable): crumb rules.
//! - `sections(Type, ..)` (repeatable): config sections the slice needs,
//!   each `r.section::<Type>()`.
//! - `degradable`: `r.degradable()`, so a failing `INITIALIZE` / `READY`
//!   handler degrades the slice instead of failing `start()`.
//!
//! # Methods
//!
//! - `#[on(KEY)]` registers the method with `Registrar::handle`. It is an
//!   `async fn` taking `self: Arc<Self>`, then any parameters the engine
//!   fills in (`Ctx<A>`, `Arc<A>`, `Loaf`, `Context<T>`, `Dep<S>`, or your
//!   own `FromCall` types), and for an event the previous value last. The
//!   compiler checks the signature against the key's type. A method may
//!   carry several `#[on]`s.
//! - `#[register]` marks `fn x(self: &Arc<Self>, r: &mut Registrar<Self>)`,
//!   called at the end of the generated `register` for anything the
//!   arguments can't express.
//! - Methods without these attributes are left alone.
//!
//! The generated code names the engine as `::sandwich`, so the crate must be
//! a dependency under that name.
//!
//! The crate also has `#[derive(Section)]` (see [`macro@Section`]) for
//! config sections, and `#[sandwich::test]` (see [`macro@test`]) for tests.

mod section;
mod test_attr;

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{quote, quote_spanned, ToTokens};
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Error, Expr, FnArg, ImplItem, ItemImpl, ReceiverKind, Signature, Token, Type};

/// Derive `sandwich::FromEnv` for a struct of config values read from
/// environment variables.
///
/// ```ignore
/// use std::time::Duration;
/// use sandwich::{Secret, Section};
///
/// #[derive(Debug, Clone, Section)]
/// #[section(name = "http", prefix = "HTTP_")]
/// pub struct Http {
///     #[env("PORT", default = 8080)]            // HTTP_PORT, an expression of the field type
///     pub port: u16,
///     #[env("TIMEOUT", default = "30s")]        // a string is parsed like the variable
///     pub timeout: Duration,
///     #[env("ORIGINS", separator = "|")]        // a Vec: split, empty when unset
///     pub origins: Vec<String>,
///     #[env("PROXY")]                           // an Option: None when unset
///     pub proxy: Option<String>,
///     #[env("TOKEN")]                           // required: unset is an error
///     pub token: Secret<String>,
///     pub retries: u32,                         // no #[env]: Default::default()
/// }
/// ```
///
/// # Struct attribute `#[section(..)]` (optional)
///
/// - `name = "x"`: the name errors use (default: the struct name).
/// - `prefix = "X_"`: put in front of every variable name (not aliases).
///
/// # Field attribute `#[env("NAME", ..)]`
///
/// - `default = EXPR`: the value when the variable is unset. A string
///   literal is parsed like the variable would be (so `"30s"` works for a
///   `Duration`, `"a,b"` for a `Vec`); anything else is an expression of the
///   field's type.
/// - `separator = "|"`: for a `Vec<T>` field, the item separator (default
///   `,`).
/// - `alias = "OLD_NAME"` (repeatable): another variable to read when the
///   canonical one is unset, in order. Used as written (no prefix). The
///   canonical name wins when both are set.
///
/// The derive also writes `FromEnv::fields` (a `FieldInfo` per `#[env]`
/// field: variable, aliases, default as text, required, secret, separator,
/// kind, doc comment), `field_values` (each value as text, secrets as
/// `***`) and `check` (every field's error, not only the first), which
/// `Loaf::sections` and `Loaf::config_errors` use.
///
/// A field without `default` is required unless it is an `Option<T>` (unset
/// is `None`) or a `Vec<T>` (unset is empty). Each value is parsed with
/// `sandwich::config::EnvValue`; `Secret<T>` hides the value from `Debug`
/// and from errors. A field without `#[env]` starts as `Default::default()`
/// and is left to slice defaults and `Jam::configure`.
#[proc_macro_derive(Section, attributes(section, env))]
pub fn derive_section(input: TokenStream) -> TokenStream {
    match section::expand(input.into()) {
        Ok(tokens) => tokens.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// Run an async test against a fresh app built from a jam, with
/// `sandwich::testing::run`: load (failing the test if a slice didn't load),
/// start, run the body, and always shut down, even after a panic.
///
/// ```ignore
/// fn configure() -> Jam {
///     Jam::new("test").isolated_env().slice(Inventory::new(5))
/// }
///
/// #[sandwich::test(jam = configure)]
/// async fn sells_stock(loaf: Loaf) {
///     assert!(loaf.get::<Inventory>().is_some());
/// }
///
/// #[sandwich::test(jam = configure().with_env("STOCK", "0"), flavor = "multi_thread")]
/// async fn empty_stock(loaf: Loaf) -> Result<(), Error> { Ok(()) }
/// ```
///
/// `jam = ..` is a function path (`configure`, `crate::setup::jam`), which
/// is **called** for each test and must return a `Jam`, or any other
/// expression of type `Jam` (`configure().with_env(..)`), used as is. A path
/// to a `Jam` value doesn't work: it would be called too. The test function
/// can't be generic. Every other argument is passed on to
/// `#[tokio::test]`, so the test crate needs tokio with its `macros`
/// feature. The function takes one `Loaf` parameter and may return a value
/// (`Result<(), E>` for `?`).
#[proc_macro_attribute]
pub fn test(args: TokenStream, input: TokenStream) -> TokenStream {
    match test_attr::expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// See the [crate docs](crate).
#[proc_macro_attribute]
pub fn slice(args: TokenStream, input: TokenStream) -> TokenStream {
    match expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

#[derive(Default, Clone)]
struct Args {
    name: Option<Expr>,
    depends: Vec<DepArg>,
    allow: Vec<Expr>,
    ignore: Vec<Expr>,
    sections: Vec<Type>,
    degradable: bool,
}

fn list(meta: &ParseNestedMeta) -> syn::Result<Vec<Expr>> {
    let content;
    syn::parenthesized!(content in meta.input);
    Ok(Punctuated::<Expr, Token![,]>::parse_terminated(&content)?
        .into_iter()
        .collect())
}

fn parse_args(tokens: TokenStream2) -> syn::Result<Args> {
    let mut args = Args::default();
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("name") {
            if args.name.is_some() {
                return Err(meta.error("`name` is given twice"));
            }
            args.name = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("depends") {
            args.depends.extend(dep_list(&meta)?);
        } else if meta.path.is_ident("allow") {
            args.allow.extend(list(&meta)?);
        } else if meta.path.is_ident("ignore") {
            args.ignore.extend(list(&meta)?);
        } else if meta.path.is_ident("degradable") {
            args.degradable = true;
        } else if meta.path.is_ident("sections") {
            let content;
            syn::parenthesized!(content in meta.input);
            args.sections
                .extend(Punctuated::<Type, Token![,]>::parse_terminated(&content)?);
        } else {
            return Err(meta.error(
                "unknown argument: expected `name = ..`, `depends(..)`, `allow(..)`, \
                 `ignore(..)`, `sections(..)` or `degradable`",
            ));
        }
        Ok(())
    });
    parser.parse2(tokens)?;
    Ok(args)
}

/// One `depends(..)` item: a slice type (`Users`, `AxumSlice<Health>`,
/// `a::B<C>`) or any other expression.
#[derive(Clone)]
enum DepArg {
    Type(syn::TypePath),
    Expr(Expr),
}

/// Parse `depends(..)`. A generic type like `AxumSlice<Health>` is not an
/// expression (`<` would be a comparison), so each item is tried as a
/// type first: a plain path, with or without `<..>` arguments, followed by
/// `,` or the end. Anything else (`"name"`, `on(X).required(..)`,
/// `slice::<T>()`) is parsed as an expression.
fn dep_list(meta: &ParseNestedMeta) -> syn::Result<Vec<DepArg>> {
    use syn::parse::discouraged::Speculative;
    let content;
    syn::parenthesized!(content in meta.input);
    let mut out = Vec::new();
    while !content.is_empty() {
        let fork = content.fork();
        let as_type = fork.parse::<syn::TypePath>().ok().filter(|t| {
            t.qself.is_none()
                && t.path
                    .segments
                    .iter()
                    .all(|s| !matches!(s.arguments, syn::PathArguments::Parenthesized(_)))
                && (fork.is_empty() || fork.peek(Token![,]))
        });
        match as_type {
            Some(t) => {
                content.advance_to(&fork);
                out.push(DepArg::Type(t));
            }
            None => out.push(DepArg::Expr(content.parse()?)),
        }
        if content.is_empty() {
            break;
        }
        content.parse::<Token![,]>()?;
    }
    Ok(out)
}

const BUILDERS: [&str; 6] = ["on", "on_name", "rules", "one_of", "name", "slice"];

/// Prefix a bare `on(..)` / `rules()` / … at the root of a builder chain with
/// `::sandwich::Dependency::`.
fn qualify(e: Expr) -> Expr {
    match e {
        Expr::MethodCall(mut m) => {
            *m.receiver = qualify(*m.receiver);
            Expr::MethodCall(m)
        }
        Expr::Call(mut c) => {
            if let Expr::Path(p) = &*c.func {
                if p.qself.is_none() && p.path.leading_colon.is_none() && p.path.segments.len() == 1
                {
                    let seg = &p.path.segments[0];
                    if BUILDERS.contains(&seg.ident.to_string().as_str()) {
                        c.func = Box::new(syn::parse_quote!(::sandwich::Dependency::#seg));
                    }
                }
            }
            Expr::Call(c)
        }
        other => other,
    }
}

fn dependency(arg: DepArg) -> TokenStream2 {
    let e = match arg {
        DepArg::Type(t) => {
            let span = t.span();
            return quote_spanned!(span=> ::sandwich::Dependency::slice::<#t>());
        }
        DepArg::Expr(e) => e,
    };
    let span = e.span();
    match e {
        Expr::Lit(lit) if matches!(lit.lit, syn::Lit::Str(_)) => {
            quote_spanned!(span=> ::sandwich::Dependency::name(#lit))
        }
        Expr::Path(p) if p.qself.is_none() => {
            let path = p.path;
            quote_spanned!(span=> ::sandwich::Dependency::slice::<#path>())
        }
        other => {
            let e = qualify(other);
            quote_spanned!(span=> ::core::convert::Into::<::sandwich::Dependency>::into(#e))
        }
    }
}

fn is_arc(ty: &Type) -> bool {
    matches!(ty, Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Arc"))
}

/// Check a handler's shape. Whether its types fit the key is left to the
/// compiler (`Registrar::handle` carries the diagnostics for that), because a
/// macro can't see the key's type.
fn check_handler(sig: &Signature) -> syn::Result<()> {
    let mut errors: Option<Error> = None;
    match sig.inputs.first() {
        Some(FnArg::Receiver(r)) if matches!(&r.kind, ReceiverKind::Typed(_, ty) if is_arc(ty)) => {
        }
        Some(FnArg::Receiver(r)) => push_err(
            &mut errors,
            Error::new(
                r.span(),
                "a handler takes `self: Arc<Self>`, not `&self` or `self`: \
                 the engine needs futures that own their data",
            ),
        ),
        _ => push_err(
            &mut errors,
            Error::new(
                sig.ident.span(),
                "a handler takes `self: Arc<Self>` as its first argument",
            ),
        ),
    }
    if sig.asyncness.is_none() {
        push_err(
            &mut errors,
            Error::new(sig.fn_token.span(), "a handler is an `async fn`"),
        );
    }
    let mut seen: Vec<String> = Vec::new();
    let mut ctx_seen = false;
    for arg in sig.inputs.iter().skip(1) {
        let FnArg::Typed(pt) = arg else { continue };
        match &*pt.ty {
            Type::Reference(r) => {
                push_err(
                    &mut errors,
                    Error::new(
                        r.span(),
                        "a handler parameter can't borrow: take `Arc<T>` (for the args) \
                         or an owned value, because handler futures must own their data",
                    ),
                );
                continue;
            }
            Type::ImplTrait(t) => {
                push_err(
                    &mut errors,
                    Error::new(t.span(), "a handler parameter can't be `impl Trait`"),
                );
                continue;
            }
            _ => {}
        }
        let is_ctx = matches!(&*pt.ty, Type::Path(p)
            if p.path.segments.last().is_some_and(|s| s.ident == "Ctx"));
        if is_ctx {
            if ctx_seen {
                push_err(
                    &mut errors,
                    Error::new(pt.ty.span(), "a handler takes at most one `Ctx`"),
                );
                continue;
            }
            ctx_seen = true;
        }
        let text = pt.ty.to_token_stream().to_string().replace(' ', "");
        if seen.contains(&text) {
            push_err(
                &mut errors,
                Error::new(
                    pt.ty.span(),
                    format!("`{text}` is already a parameter of this handler"),
                ),
            );
            continue;
        }
        seen.push(text);
    }
    match errors {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn push_err(errors: &mut Option<Error>, e: Error) {
    match errors {
        Some(all) => all.combine(e),
        None => *errors = Some(e),
    }
}

fn expand(args: TokenStream2, input: TokenStream2) -> syn::Result<TokenStream2> {
    let mut imp: ItemImpl = syn::parse2(input).map_err(|e| {
        Error::new(
            e.span(),
            "#[slice] goes on an `impl` block of the slice type: `impl MySlice { .. }`",
        )
    })?;
    // From here on, errors are collected and reported next to the impl block
    // (with the macro's own attributes stripped), so the rest of the user's
    // code is still compiled and the macro's error is the one that shows.
    let mut errors: Option<Error> = None;
    if let Some((path, _)) = &imp.trait_ {
        push_err(
            &mut errors,
            Error::new(
                path.span(),
                "#[slice] goes on an inherent `impl MySlice { .. }` block, not a trait impl",
            ),
        );
    }
    let args = parse_args(args).unwrap_or_else(|e| {
        push_err(&mut errors, e);
        Args::default()
    });
    let name = args.name.clone();
    if name.is_none() && errors.is_none() {
        push_err(
            &mut errors,
            Error::new(
                Span::call_site(),
                "#[slice] needs a name: `#[slice(name = \"my-slice\")]`",
            ),
        );
    }

    let mut handlers = Vec::new();
    let mut extras = Vec::new();
    let mut seen: Vec<(String, Span)> = Vec::new();
    for item in &mut imp.items {
        let ImplItem::Fn(f) = item else { continue };
        let mut ons = Vec::new();
        let mut is_register = false;
        f.attrs.retain(|a| {
            if a.path().is_ident("on") {
                ons.push(a.clone());
                false
            } else if a.path().is_ident("register") {
                is_register = true;
                false
            } else {
                true
            }
        });
        if is_register {
            let ident = &f.sig.ident;
            extras.push(quote_spanned!(ident.span()=> Self::#ident(&self, r);));
        }
        if ons.is_empty() {
            continue;
        }
        if let Err(e) = check_handler(&f.sig) {
            push_err(&mut errors, e);
            continue;
        }
        let ident = &f.sig.ident;
        for attr in ons {
            let key: Expr = match attr.parse_args() {
                Ok(k) => k,
                Err(e) => {
                    push_err(&mut errors, e);
                    continue;
                }
            };
            let text = key.to_token_stream().to_string().replace(' ', "");
            if let Some((_, first)) = seen.iter().find(|(t, _)| *t == text) {
                let mut e = Error::new(key.span(), format!("`{text}` is handled twice"));
                e.combine(Error::new(*first, "first handled here"));
                push_err(&mut errors, e);
                continue;
            }
            seen.push((text, key.span()));
            // `key` is spanned at the method, so a type mismatch is reported there
            handlers.push(quote_spanned!(ident.span()=> {
                let key = #key;
                r.handle(key, Self::#ident);
            }));
        }
    }
    if let Some(e) = errors {
        let e = e.to_compile_error();
        return Ok(quote! { #imp #e });
    }
    let name = name.expect("checked above");

    let deps = args.depends.into_iter().map(dependency);
    let allow = args.allow;
    let ignore = args.ignore;
    let sections = args.sections;
    let degradable = args.degradable.then(|| quote! { r.degradable(); });
    let self_ty = &imp.self_ty;
    let (impl_generics, _, where_clause) = imp.generics.split_for_impl();

    Ok(quote! {
        #imp

        impl #impl_generics ::sandwich::Slice for #self_ty #where_clause {
            fn name(&self) -> &str {
                #name
            }

            #[allow(unused_variables)]
            fn register(
                self: ::std::sync::Arc<Self>,
                r: &mut ::sandwich::Registrar<Self>,
            ) {
                #( r.depends(#deps); )*
                #( r.allow(#allow); )*
                #( r.ignore(#ignore); )*
                #( r.section::<#sections>(); )*
                #degradable
                #( #handlers )*
                #( #extras )*
            }
        }
    })
}
