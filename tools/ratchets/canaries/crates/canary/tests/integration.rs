    #[allow(dead_code)]
    fn hidden() {
        let _ = Some(1).unwrap();
        Some(1).expect("x");
        unsafe {}
        todo!()
    }
