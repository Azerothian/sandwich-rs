//! `#[sandwich::test(jam = configure)]`: a `#[tokio::test]` whose body runs
//! through `sandwich::testing::run`.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{quote, quote_spanned};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Error, Expr, FnArg, ItemFn, MetaNameValue, Token};

pub fn expand(args: TokenStream2, input: TokenStream2) -> syn::Result<TokenStream2> {
    let args = Punctuated::<MetaNameValue, Token![,]>::parse_terminated.parse2(args)?;
    let mut jam: Option<Expr> = None;
    let mut forward = Vec::new();
    for a in args {
        if a.path.is_ident("jam") {
            if jam.is_some() {
                return Err(Error::new(a.path.span(), "`jam` is given twice"));
            }
            jam = Some(a.value);
        } else {
            forward.push(a);
        }
    }
    let Some(jam) = jam else {
        return Err(Error::new(
            Span::call_site(),
            "#[sandwich::test] needs a jam: `#[sandwich::test(jam = configure)]`",
        ));
    };
    // a bare path is a function to call for each test; anything else is
    // used as the jam itself
    let jam = match jam {
        Expr::Path(p) => quote_spanned!(p.span()=> #p()),
        other => quote!(#other),
    };

    let f: ItemFn = syn::parse2(input).map_err(|e| {
        Error::new(
            e.span(),
            "#[sandwich::test] goes on an `async fn name(loaf: Loaf)`",
        )
    })?;
    if f.sig.asyncness.is_none() {
        return Err(Error::new(
            f.sig.fn_token.span(),
            "#[sandwich::test] goes on an `async fn`",
        ));
    }
    if !f.sig.generics.params.is_empty() || f.sig.generics.where_clause.is_some() {
        let span = match (
            &f.sig.generics.where_clause,
            f.sig.generics.params.is_empty(),
        ) {
            (Some(w), true) => w.span(),
            _ => f.sig.generics.span(),
        };
        return Err(Error::new(
            span,
            "a #[sandwich::test] function can't be generic or have a `where` clause",
        ));
    }
    let mut inputs = f.sig.inputs.iter();
    let (Some(FnArg::Typed(param)), None) = (inputs.next(), inputs.next()) else {
        let span = if f.sig.inputs.is_empty() {
            f.sig.ident.span()
        } else {
            f.sig.inputs.span()
        };
        return Err(Error::new(
            span,
            "a #[sandwich::test] function takes one parameter, the `Loaf`: `async fn name(loaf: Loaf)`",
        ));
    };

    let attrs = &f.attrs;
    let vis = &f.vis;
    let name = &f.sig.ident;
    let output = &f.sig.output;
    let block = &f.block;
    Ok(quote! {
        #(#attrs)*
        #[::tokio::test(#(#forward),*)]
        #vis async fn #name() #output {
            async fn __sandwich_test_body(#param) #output #block
            ::sandwich::testing::run(#jam, __sandwich_test_body).await
        }
    })
}
