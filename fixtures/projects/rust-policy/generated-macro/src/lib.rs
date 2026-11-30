use proc_macro::TokenStream;

#[proc_macro]
pub fn generate(_input: TokenStream) -> TokenStream {
    "pub fn from_macro() -> u32 { 2 }".parse().unwrap()
}
