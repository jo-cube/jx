use serde_json::Value;

#[test]
fn acquisition_lookup_and_string_results() {
    let cases: Value =
        serde_json::from_str(include_str!("../../../tests/semantics/acquisition.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let expression = jx::compile(case["expr"].as_str().unwrap()).unwrap();
        let input = case.get("input").map_or_else(
            || serde_json::to_vec(&case["data"]).unwrap(),
            |s| s.as_str().unwrap().as_bytes().to_vec(),
        );
        let mut items = Vec::new();
        let result = expression.evaluate(&input).and_then(|result| {
            result.for_each(|v| {
                let mut bytes = Vec::new();
                v.write_compact(&mut bytes).unwrap();
                items.push(serde_json::from_slice::<Value>(&bytes).unwrap());
            })
        });
        if let Some(error) = case.get("error") {
            assert_eq!(
                format!("{:?}", result.unwrap_err().kind),
                error.as_str().unwrap(),
                "{case}"
            );
            assert!(items.is_empty(), "{case}");
        } else {
            result.unwrap();
            assert_eq!(Value::Array(items), case["items"], "{case}");
        }
    }
}

#[test]
fn captured_arguments_borrow_input_and_validation_precedes_effects() {
    let expr = jx::compile("function($x){$x}(a)").unwrap();
    let input = br#"{"a":{"label":"bytes"}}"#;
    expr.evaluate(input)
        .unwrap()
        .for_each(|v| {
            let raw = v.as_raw().unwrap();
            assert_eq!(raw.as_bytes(), br#"{"label":"bytes"}"#);
            let start = input.as_ptr() as usize;
            assert!((start..start + input.len()).contains(&(raw.as_bytes().as_ptr() as usize)));
        })
        .unwrap();
    for source in [
        "function($a,$b)<nn:n>{$a+$b}(a,b)",
        "function($a){$error('body')}(a)",
    ] {
        let expr = jx::compile(source).unwrap();
        for input in [
            br#"{"a":1,"b":null,"bad":[0,]}"#.as_slice(),
            b"{\"a\":1} trailing",
            b"{\"a\":1,\"bad\":\"\xff\"}",
        ] {
            assert_eq!(
                expr.evaluate(input).unwrap_err().kind,
                jx::ErrorKind::InvalidJson
            );
        }
    }
}

#[test]
fn escaped_demands_preserve_decoded_key_order_and_replacement() {
    let source = "{'a':a,'b':b,'nested':x.y,'face':`😀`,'bmp':`\u{e000}`,'slash':`a/b`}";
    let input = br#"{"\u0061":1,"a":2,"\u0061\ud800":99,"\u0062":3,"x":{"y":4},"\u0078":{},"\ud83d\ude00":5,"\ue000":6,"a\/b":7,"\ud800":99}"#;
    for (source, input, expected) in [
        (
            source.to_owned(),
            input.to_vec(),
            br#"{"a":2,"b":3,"face":5,"bmp":6,"slash":7}"#.as_slice(),
        ),
        (
            format!("[rows.{source}]"),
            [b"{\"rows\":[".as_slice(), input, b",", input, b"]}"].concat(),
            br#"[{"a":2,"b":3,"face":5,"bmp":6,"slash":7},{"a":2,"b":3,"face":5,"bmp":6,"slash":7}]"#,
        ),
        (
            "{'a':a}".to_owned(),
            br#"{"\ud800":99,"\u0061":1,"a":2}"#.to_vec(),
            br#"{"a":2}"#,
        ),
    ] {
        let expression = jx::compile(&source).unwrap();
        let plan = jx::InputPlan::new([&expression]);
        for validated in [false, true] {
            let prepared = if validated {
                plan.prepare_validated(jx::validate(&input).unwrap())
            } else {
                plan.prepare(&input).unwrap()
            };
            let mut out = Vec::new();
            prepared
                .evaluate(0)
                .unwrap()
                .single()
                .unwrap()
                .unwrap()
                .write_compact(&mut out)
                .unwrap();
            assert_eq!(out, expected, "{source}");
        }
        let mut malformed = input;
        malformed.extend_from_slice(b" false");
        assert_eq!(
            expression.evaluate(&malformed).unwrap_err().kind,
            jx::ErrorKind::InvalidJson
        );
    }
}

#[test]
fn demanded_keys_match_exactly_across_schema_sizes() {
    let long = "x".repeat(64);
    let longer = "x".repeat(65);
    let names = [
        "",
        "a",
        "abcdefghA",
        "abcdefghB",
        "a\0",
        "éclair",
        "😀",
        "a/b",
        "id",
        "items",
        "tenant",
        "price",
        "qty",
        "longer_than_eight",
        "abcdefgh",
        "abcdefg",
        "abcdef",
        "abcde",
        "abcd",
        "abc",
        "ab",
        long.as_str(),
        longer.as_str(),
    ];
    for count in [1, 2, 3, 4, 5, names.len()] {
        let names = &names[..count];
        let source = format!(
            "{{{}}}",
            names
                .iter()
                .enumerate()
                .map(|(i, name)| format!("'k{i}':`{name}`"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut members = vec![r#""abcdefghC":999,"abcdefghAB":999,"absent":999"#.to_owned()];
        let mut expected = serde_json::Map::new();
        for (i, name) in names.iter().enumerate() {
            members.push(format!("{}:{i}", serde_json::to_string(name).unwrap()));
            let escaped = name
                .encode_utf16()
                .map(|unit| format!("\\u{unit:04x}"))
                .collect::<String>();
            members.push(format!("\"{escaped}\":{}", i + 100));
            expected.insert(format!("k{i}"), Value::from(i + 100));
        }
        members.push(r#""abcdefghC":999,"abcdefghAB":999,"absent":999"#.to_owned());
        members.push(r#""\ud800":999"#.to_owned());
        let input = format!("{{{}}}", members.join(",")).into_bytes();
        let expression = jx::compile(&source).unwrap();
        let plan = jx::InputPlan::new([&expression]);
        let mut workspace = jx::execution::Workspace::default();
        for validated in [false, true] {
            let prepared = if validated {
                plan.prepare_validated_with_workspace(jx::validate(&input).unwrap(), &mut workspace)
            } else {
                plan.prepare_with_workspace(&input, &mut workspace).unwrap()
            };
            let mut out = Vec::new();
            assert!(prepared.write_json(0, &mut out).unwrap());
            assert_eq!(
                serde_json::from_slice::<Value>(&out).unwrap(),
                Value::Object(expected.clone()),
                "{source}"
            );
        }
        let missing = br#"{"abcdefghC":999,"abcdefghAB":999,"absent":999,"\ud800":999}"#;
        let mut out = Vec::new();
        assert!(
            plan.prepare(missing)
                .unwrap()
                .write_json(0, &mut out)
                .unwrap()
        );
        assert_eq!(out, b"{}", "{source}");
    }
}

#[test]
fn nested_demanded_keys_keep_independent_lookup_tables() {
    let expression =
        jx::compile("{'p':left.price,'q':left.qty,'s':right.sku,'r':right.qty,'t':tail}").unwrap();
    let plan = jx::InputPlan::new([&expression]);
    let mut workspace = jx::execution::Workspace::default();
    for (input, expected) in [
        (
            br#"{"left":{"price":1,"qty":2},"right":{"sku":"old","qty":4,"\u0073ku":"new"},"tail":5,"left":{"qty":3}}"#.as_slice(),
            serde_json::json!({"q":3,"s":"new","r":4,"t":5}),
        ),
        (
            br#"{"right":{"qty":8},"left":{"price":7},"tail":9}"#,
            serde_json::json!({"p":7,"r":8,"t":9}),
        ),
    ] {
        for validated in [false, true] {
            let prepared = if validated {
                plan.prepare_validated_with_workspace(jx::validate(input).unwrap(), &mut workspace)
            } else {
                plan.prepare_with_workspace(input, &mut workspace).unwrap()
            };
            let mut out = Vec::new();
            assert!(prepared.write_json(0, &mut out).unwrap());
            assert_eq!(serde_json::from_slice::<Value>(&out).unwrap(), expected);
        }
    }
}
