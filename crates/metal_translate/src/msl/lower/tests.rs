use super::*;

fn dynamic_extracts(source: &str) -> usize {
    let module = crate::msl::parse_msl(source).expect("source lowers");
    module.functions[0]
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter(|instruction| {
            matches!(
                instruction.kind,
                InstructionKind::VectorExtractDynamic { .. }
            )
        })
        .count()
}

#[test]
fn defined_query_rejects_a_shadowing_local_or_parameter() {
    for (parameter, local) in [("", "uint slot = 1;"), ("uint slot [[sample_id]]", "")] {
        let source = format!(
            "constant uint slot [[function_constant(0)]];
             fragment float4 frag({parameter}) {{
                 {local}
                 return is_function_constant_defined(slot) ? float4(1.0) : float4(0.0);
             }}"
        );
        let error = crate::msl::parse_msl(&source).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("slot is not a function constant"),
            "{error}"
        );
    }
}

#[test]
fn color_attributes_require_one_binding_and_one_index() {
    for (attributes, diagnostic) in [
        ("[[color(0), color(1)]]", "multiple stage output bindings"),
        (
            "[[color(0)]] [[color(0)]]",
            "multiple stage output bindings",
        ),
        ("[[color()]]", "[[color]] takes one argument"),
        ("[[color(0, 1)]]", "[[color]] takes one argument"),
    ] {
        let source = format!(
            "struct Out {{ float4 rgba {attributes}; }};
             fragment Out frag() {{ Out out; out.rgba = float4(1.0); return out; }}"
        );
        let error = crate::msl::parse_msl(&source).unwrap_err();
        assert!(
            error.to_string().contains(diagnostic),
            "{attributes}: {error}"
        );
    }
}

#[test]
fn a_local_hides_a_global_constant_in_vector_indices() {
    let source = r#"
        constant uint lane = 0;
        fragment float4 frag() {
            uint lane = 1;
            float4 v = float4(1.0, 2.0, 3.0, 4.0);
            return float4(v[lane]);
        }
    "#;
    assert_eq!(dynamic_extracts(source), 1);
}

#[test]
fn a_parameter_hides_a_global_constant_in_vector_indices() {
    let source = r#"
        constant uint lane = 0;
        fragment float4 frag(uint lane [[sample_id]]) {
            float4 v = float4(1.0, 2.0, 3.0, 4.0);
            return float4(v[lane]);
        }
    "#;
    assert_eq!(dynamic_extracts(source), 1);
}

#[test]
fn a_local_array_hides_a_global_constant_array() {
    let source = r#"
        constant uint lanes[2] = {0, 1};
        fragment float4 frag() {
            uint lanes[2] = {1, 0};
            float4 v = float4(1.0, 2.0, 3.0, 4.0);
            return float4(v[lanes[0]]);
        }
    "#;
    assert_eq!(dynamic_extracts(source), 1);
}

#[test]
fn global_constant_folding_resumes_after_a_local_scope() {
    let source = r#"
        constant uint lane = 0;
        fragment float4 frag() {
            float4 v = float4(1.0, 2.0, 3.0, 4.0);
            float result = 0.0;
            {
                uint lane = 1;
                result = v[lane];
            }
            return float4(result + v[lane]);
        }
    "#;
    assert_eq!(dynamic_extracts(source), 1);
}

#[test]
fn shadowing_reaches_nested_constant_expressions() {
    for index in [
        "+lane",
        "-lane",
        "uint(lane)",
        "lane + 0",
        "0 + lane",
        "lanes[lane]",
    ] {
        let source = format!(
            r#"
                constant uint lane = 0;
                constant uint lanes[2] = {{0, 1}};
                fragment float4 frag() {{
                    uint lane = 1;
                    float4 v = float4(1.0, 2.0, 3.0, 4.0);
                    return float4(v[{index}]);
                }}
            "#
        );
        assert_eq!(dynamic_extracts(&source), 1, "{index}");
    }
}

#[test]
fn global_initializers_ignore_body_shadowing() {
    let source = r#"
        constant uint lane = 0;
        constant uint alias = lane + 1;
        constant uint lanes[1] = {alias};
    "#;
    let tokens = crate::msl::lex::lex(source, 1).unwrap();
    let program = crate::msl::parse::parse(&tokens).unwrap();
    let mut module = Module {
        functions: Vec::new(),
        entries: Vec::new(),
        globals: Vec::new(),
        static_initializers: Vec::new(),
    };
    let context = Context::new(&program, &mut module).unwrap();
    let ident = |name: &str| Expr {
        kind: ExprKind::Ident(name.to_owned()),
        line: 1,
    };
    let indexed = Expr {
        kind: ExprKind::Index(
            Box::new(ident("lanes")),
            Box::new(Expr {
                kind: ExprKind::Int {
                    value: 0,
                    unsigned: true,
                },
                line: 1,
            }),
        ),
        line: 1,
    };
    let shadowed = |name: &str| name == "lane" || name == "alias";
    assert!(matches!(
        context.const_number_in(&indexed, &shadowed),
        Some(Number::Int(1))
    ));
    assert!(matches!(
        context.const_number_in(&ident("alias"), &|name| name == "lane"),
        Some(Number::Int(1))
    ));
    assert!(
        context
            .const_number_in(&ident("alias"), &shadowed)
            .is_none()
    );
}

#[test]
fn a_shadowed_resource_array_index_is_rejected() {
    let source = r#"
        constant uint slot = 0;
        struct Args { texture2d<float> textures[2] [[id(0)]]; };
        fragment float4 frag(constant Args& args [[buffer(0)]]) {
            uint slot = 1;
            return args.textures[slot].read(uint2(0));
        }
    "#;
    let error = crate::msl::parse_msl(source).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("dynamic argument buffer resource array index"),
        "{error}"
    );
}

#[test]
fn a_shadowed_argument_record_index_is_rejected() {
    let source = r#"
        constant uint record = 0;
        struct Args { texture2d<float> texture [[id(0)]]; };
        fragment float4 frag(constant Args* args [[buffer(0)]]) {
            uint record = 1;
            return args[record].texture.read(uint2(0));
        }
    "#;
    let error = crate::msl::parse_msl(source).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("indexing an array of argument buffer records"),
        "{error}"
    );
}

#[test]
fn a_shadowed_gather_component_is_rejected() {
    let source = r#"
        constant uint channel = 0;
        fragment float4 frag(texture2d<float> t [[texture(0)]], sampler s [[sampler(0)]]) {
            uint channel = 1;
            return t.gather(s, float2(0.0), int2(0), channel);
        }
    "#;
    let error = crate::msl::parse_msl(source).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("an index must be a constant integer"),
        "{error}"
    );
}

#[test]
fn a_shadowed_texture_write_level_is_not_assumed_zero() {
    let source = r#"
        constant uint level = 0;
        kernel void k(texture2d<float, access::write> out [[texture(0)]]) {
            uint level = 1;
            out.write(float4(1.0), uint2(0), level);
        }
    "#;
    let error = crate::msl::parse_msl(source).unwrap_err();
    assert!(
        error.to_string().contains("level other than zero"),
        "{error}"
    );
}
