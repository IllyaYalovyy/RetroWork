mod a {
    pub mod b {
        pub mod c {
            pub mod d {
                pub mod e {
                    #[cfg(any())]
                    pub mod gated {
                        pub mod outside;
                    }
                }
            }
        }
    }
}

fn main() {}
