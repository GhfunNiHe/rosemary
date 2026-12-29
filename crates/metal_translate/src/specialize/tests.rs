use super::*;
use crate::ir::{
    Block, BlockId, EntryPoint, FunctionConstantSlot, Instruction, IntegerBinaryOp, Parameter,
    Stage,
};
use crate::{PassPipeline, TargetProfile, emit_spirv};

const BOOL: u64 = 53;
const UINT2: u64 = 34;

fn byte() -> Type {
    Type::Int {
        bits: 8,
        signed: false,
    }
}

fn constant_pointer(ty: Type) -> Type {
    Type::Pointer {
        space: AddressSpace::Constant,
        pointee: Box::new(ty),
    }
}

fn device_pointer() -> Type {
    Type::Pointer {
        space: AddressSpace::Device,
        pointee: Box::new(Type::u32()),
    }
}

fn global(ty: &Type, index: u32) -> Operand {
    Operand::Global {
        index,
        ty: constant_pointer(ty.clone()),
    }
}

fn instruction(result: Option<u32>, kind: InstructionKind) -> Instruction {
    Instruction {
        result: result.map(ValueId),
        kind,
    }
}

/// A kernel which stores `use_fog ? 7 : 3` when its `use_fog` function
/// constant is defined and true, and 1 when it is not defined at all.
///
/// ```text
/// constant bool use_fog [[function_constant(0)]];
/// constant bool fog_off = !use_fog;           // a static initializer
/// kernel void k(device uint* out) {
///     *out = is_function_constant_defined(use_fog) ? (fog_off ? 3 : 7) : 1;
/// }
/// ```
fn fog_module() -> Module {
    let fog_slot = FunctionConstantSlot {
        index: 0,
        name: "use_fog".to_owned(),
        encoding: "b".to_owned(),
    };
    let globals = vec![
        GlobalVariable {
            name: "use_fog.MTL_FC_INIT_0_b".to_owned(),
            space: AddressSpace::Constant,
            ty: byte(),
            initializer: Some(Operand::Undef(byte())),
            function_constant: Some(fog_slot),
        },
        GlobalVariable {
            name: "fog_off".to_owned(),
            space: AddressSpace::Constant,
            ty: byte(),
            initializer: Some(Operand::Integer {
                ty: byte(),
                value: 0,
            }),
            function_constant: None,
        },
    ];
    let initializer = Function {
        name: "_GLOBAL__sub_I_fog".to_owned(),
        result: Type::Void,
        parameters: Vec::new(),
        values: vec![byte(), byte()],
        blocks: vec![Block {
            id: BlockId(0),
            name: "entry".to_owned(),
            instructions: vec![
                instruction(
                    Some(0),
                    InstructionKind::Load {
                        pointer: global(&byte(), 0),
                    },
                ),
                instruction(
                    Some(1),
                    InstructionKind::IntegerBinary {
                        op: IntegerBinaryOp::Xor,
                        lhs: Operand::Value(ValueId(0)),
                        rhs: Operand::Integer {
                            ty: byte(),
                            value: 1,
                        },
                    },
                ),
                instruction(
                    None,
                    InstructionKind::Store {
                        pointer: global(&byte(), 1),
                        value: Operand::Value(ValueId(1)),
                    },
                ),
            ],
            terminator: Terminator::Return(None),
        }],
    };
    // %1 = defined(use_fog); %2 = load fog_off; %3 = trunc %2;
    // %4 = select %3, 3, 7; %5 = select %1, %4, 1; store %5
    let kernel = Function {
        name: "k".to_owned(),
        result: Type::Void,
        parameters: vec![Parameter {
            value: ValueId(0),
            name: "out".to_owned(),
            ty: device_pointer(),
        }],
        values: vec![
            device_pointer(),
            Type::Bool,
            byte(),
            Type::Bool,
            Type::u32(),
            Type::u32(),
        ],
        blocks: vec![Block {
            id: BlockId(0),
            name: "entry".to_owned(),
            instructions: vec![
                instruction(
                    Some(1),
                    InstructionKind::FunctionConstantDefined {
                        constant: global(&byte(), 0),
                    },
                ),
                instruction(
                    Some(2),
                    InstructionKind::Load {
                        pointer: global(&byte(), 1),
                    },
                ),
                instruction(
                    Some(3),
                    InstructionKind::Convert {
                        op: crate::ir::ConvertOp::IntegerTruncate,
                        value: Operand::Value(ValueId(2)),
                    },
                ),
                instruction(
                    Some(4),
                    InstructionKind::Select {
                        condition: Operand::Value(ValueId(3)),
                        on_true: Operand::u32(3),
                        on_false: Operand::u32(7),
                    },
                ),
                instruction(
                    Some(5),
                    InstructionKind::Select {
                        condition: Operand::Value(ValueId(1)),
                        on_true: Operand::Value(ValueId(4)),
                        on_false: Operand::u32(1),
                    },
                ),
                instruction(
                    None,
                    InstructionKind::Store {
                        pointer: Operand::Value(ValueId(0)),
                        value: Operand::Value(ValueId(5)),
                    },
                ),
            ],
            terminator: Terminator::Return(None),
        }],
    };
    let module = Module {
        functions: vec![kernel],
        entries: vec![EntryPoint {
            argument_buffers: Vec::new(),
            early_fragment_tests: false,
            max_total_threads: None,
            function: 0,
            stage: Stage::Kernel,
            resources: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
        }],
        globals,
        static_initializers: vec![initializer],
    };
    module.verify().expect("the test module is valid");
    module
}

/// Specialize, optimize, and answer what the kernel stores.
fn stored(values: &FunctionConstantValues) -> Operand {
    let mut module = fog_module();
    specialize(&mut module, values).expect("specialization succeeds");
    assert!(module.static_initializers.is_empty(), "initializers ran");
    PassPipeline::default().run(&mut module).expect("passes");
    module.verify().expect("valid after specialization");
    let instructions = &module.functions[0].blocks[0].instructions;
    let [store] = instructions.as_slice() else {
        panic!("the kernel folds to one store, not {instructions:#?}");
    };
    let InstructionKind::Store { value, .. } = &store.kind else {
        panic!("not a store: {store:?}");
    };
    value.clone()
}

#[test]
fn a_function_constant_and_what_derives_from_it_fold_away() {
    let mut on = FunctionConstantValues::new();
    on.set_index(0, BOOL, &[1]).unwrap();
    assert_eq!(stored(&on), Operand::u32(7));

    let mut off = FunctionConstantValues::new();
    off.set_name("use_fog", BOOL, &[0]).unwrap();
    assert_eq!(stored(&off), Operand::u32(3), "looked up by name");

    // Metal reads any nonzero byte as true.
    let mut two = FunctionConstantValues::new();
    two.set_index(0, BOOL, &[2]).unwrap();
    assert_eq!(stored(&two), Operand::u32(7));
}

#[test]
fn an_undefined_function_constant_answers_false_and_stays_undefined() {
    assert_eq!(stored(&FunctionConstantValues::new()), Operand::u32(1));

    let mut module = fog_module();
    specialize(&mut module, &FunctionConstantValues::new()).unwrap();
    assert_eq!(
        module.globals[1].initializer,
        Some(Operand::Undef(byte())),
        "a constant derived from an undefined one is undefined"
    );
}

#[test]
fn a_value_of_the_wrong_type_is_rejected() {
    let mut wrong = FunctionConstantValues::new();
    wrong.set_index(0, UINT2, &[0; 8]).unwrap();
    let error = specialize(&mut fog_module(), &wrong).unwrap_err();
    assert_eq!(error.diagnostics[0].phase, Phase::Specialization);
    assert!(error.to_string().contains("use_fog"), "{error}");
}

#[test]
fn values_are_read_at_their_width() {
    let uint2 = Type::Vector {
        element: Box::new(Type::u32()),
        lanes: 2,
    };
    let bytes = [7u32.to_le_bytes(), 11u32.to_le_bytes()].concat();
    assert_eq!(
        decode(&uint2, &bytes, false),
        Some(Operand::Composite {
            ty: uint2.clone(),
            elements: vec![Operand::u32(7), Operand::u32(11)],
        })
    );
    assert_eq!(decode(&uint2, &bytes[..7], false), None, "too few bytes");
    assert_eq!(metal_data_type_size(UINT2), Some(8));
    assert_eq!(metal_data_type_size(BOOL), Some(1));
    assert_eq!(metal_data_type_size(58), None, "a texture is no constant");
    assert!(
        FunctionConstantValues::new()
            .set_index(0, 29, &[0; 3])
            .is_err()
    );
}

#[test]
fn air_names_its_function_constants_by_index_and_type() {
    assert_eq!(
        parse_slot_name("lanes.MTL_FC_INIT_3_Dv2_j"),
        Some(FunctionConstantSlot {
            index: 3,
            name: "lanes".to_owned(),
            encoding: "Dv2_j".to_owned(),
        })
    );
    assert_eq!(parse_slot_name("aoCache1"), None);
    let uint2 = Type::Vector {
        element: Box::new(Type::u32()),
        lanes: 2,
    };
    assert!(encoding_matches(&uint2, "Dv2_j"));
    assert!(!encoding_matches(&uint2, "Dv3_j"));
    assert!(encoding_matches(&byte(), "b"));
    assert!(encoding_matches(&Type::Float { bits: 16 }, "Dh"));
    assert!(!encoding_matches(&Type::u32(), "f"));
}

#[test]
fn a_module_with_initializers_is_not_emitted_unspecialized() {
    let error = emit_spirv(&fog_module(), &TargetProfile::vulkan_1_3()).unwrap_err();
    assert!(error.to_string().contains("specialize"), "{error}");
}

#[test]
fn an_initializer_which_does_more_than_compute_constants_is_rejected() {
    let mut module = fog_module();
    module.static_initializers[0].blocks[0].instructions.insert(
        0,
        Instruction {
            result: None,
            kind: InstructionKind::DiscardFragment,
        },
    );
    let error = specialize(&mut module, &FunctionConstantValues::new()).unwrap_err();
    assert!(error.to_string().contains("fragment discard"), "{error}");
}

#[test]
fn msl_color_attribute_resolves_derived_function_constant() {
    let source = r#"
        constant uint rp_output_remap_mask [[ function_constant(1) ]];
        constant const uint rp_output_remap_0 = (rp_output_remap_mask >> 0) & 0xF;
        struct Out { float4 color [[ color(rp_output_remap_0) ]]; };
        fragment Out frag() {
            Out o;
            o.color = float4(1.0);
            return o;
        }
    "#;
    let parsed = crate::msl::parse_msl(source).unwrap();
    let reflected = crate::entry_function_constants(&parsed);
    assert_eq!(reflected.len(), 1);
    assert_eq!(reflected[0].len(), 1);
    assert_eq!(reflected[0][0].index, 1);

    let mut values = FunctionConstantValues::new();
    values
        .set_index(1, crate::MTL_DATA_TYPE_UINT, &3u32.to_le_bytes())
        .unwrap();
    let mut target = TargetProfile::vulkan_1_3();
    target.shader_draw_parameters = true;
    let translated = crate::translate_msl_specialized(
        source,
        &[],
        &target,
        &crate::PassPipeline::default(),
        &values,
    )
    .unwrap();
    assert_eq!(translated.entries.len(), 1);
    assert!(!translated.entries[0].words.is_empty());
}

fn color_source(second_attributes: &str) -> String {
    format!(
        r#"
            constant uint attachment [[function_constant(1)]];
            constant uint derived = attachment & 15;
            constant bool enabled [[function_constant(2)]];
            struct Out {{
                float4 first [[color(0), index(0)]];
                float4 second [[{second_attributes}]];
            }};
            fragment Out frag() {{
                Out out;
                out.first = float4(1.0);
                out.second = float4(2.0);
                return out;
            }}
        "#
    )
}

fn color_module(second: &str) -> Module {
    let source = color_source(&format!("color({second})"));
    crate::msl::parse_msl(&source).expect("color outputs lower before specialization")
}

fn color_values(index: u32) -> FunctionConstantValues {
    let mut values = FunctionConstantValues::new();
    values
        .set_index(1, MTL_DATA_TYPE_UINT, &index.to_le_bytes())
        .unwrap();
    values
}

#[test]
fn dual_source_outputs_share_a_literal_or_specialized_color_location() {
    for location in ["0", "derived"] {
        let source = color_source(&format!("color({location}), index(1)"));
        let mut module = crate::msl::parse_msl(&source).unwrap();
        specialize(&mut module, &color_values(0)).unwrap();
        assert_eq!(
            module.entries[0].outputs[1].binding,
            crate::ir::StageBinding::RenderTarget {
                index: 0,
                source: 1,
            }
        );
    }
}

#[test]
fn invalid_blend_source_is_rejected_before_location_specialization() {
    for location in ["0", "derived"] {
        let source = color_source(&format!("color({location}), index(2)"));
        let error = crate::msl::parse_msl(&source).unwrap_err();
        assert!(error.to_string().contains("blend source"), "{error}");
    }
}

#[test]
fn fragment_location_conflicts_with_blend_source_zero() {
    let mut module = color_module("0");
    module.entries[0].outputs[0].binding = crate::ir::StageBinding::Location {
        location: 0,
        interpolation: None,
    };
    let error = specialize(&mut module, &FunctionConstantValues::new()).unwrap_err();
    assert!(error.to_string().contains("duplicate"), "{error}");
}

#[test]
fn gated_color_output_only_conflicts_when_enabled() {
    let source = color_source("color(0), function_constant(enabled)");
    let mut module = crate::msl::parse_msl(&source).unwrap();
    specialize(&mut module, &FunctionConstantValues::new()).unwrap();
    assert!(module.entries[0].outputs[1].gate.is_some());

    let mut values = FunctionConstantValues::new();
    values.set_index(2, MTL_DATA_TYPE_BOOL, &[0]).unwrap();
    let mut disabled = crate::msl::parse_msl(&source).unwrap();
    specialize(&mut disabled, &values).unwrap();
    assert_eq!(disabled.entries[0].outputs.len(), 1);

    values.set_index(2, MTL_DATA_TYPE_BOOL, &[1]).unwrap();
    let mut enabled = crate::msl::parse_msl(&source).unwrap();
    let error = specialize(&mut enabled, &values).unwrap_err();
    assert!(error.to_string().contains("duplicate"), "{error}");
}

#[test]
fn duplicate_color_locations_after_specialization_are_rejected() {
    let error = specialize(&mut color_module("derived"), &color_values(0)).unwrap_err();
    assert_eq!(error.diagnostics[0].phase, Phase::Specialization);
    assert!(
        error
            .to_string()
            .contains("frag has duplicate color attachment location 0"),
        "{error}"
    );
}

#[test]
fn out_of_range_color_locations_after_specialization_are_rejected() {
    let error = specialize(&mut color_module("derived"), &color_values(8)).unwrap_err();
    assert_eq!(error.diagnostics[0].phase, Phase::Specialization);
    assert!(
        error
            .to_string()
            .contains("color attachment location 8 is out of range"),
        "{error}"
    );
}

#[test]
fn literal_color_locations_are_also_validated() {
    for (index, reason) in [("0", "duplicate"), ("8", "out of range")] {
        let error =
            specialize(&mut color_module(index), &FunctionConstantValues::new()).unwrap_err();
        assert_eq!(error.diagnostics[0].phase, Phase::Specialization);
        assert!(error.to_string().contains(reason), "{error}");
    }
}

#[test]
fn distinct_color_locations_at_the_limit_are_accepted() {
    let mut module = color_module("derived");
    specialize(&mut module, &color_values(7)).unwrap();
    assert_eq!(
        module.entries[0].outputs[1].binding,
        crate::ir::StageBinding::RenderTarget {
            index: 7,
            source: 0,
        }
    );
}

#[test]
fn undefined_color_locations_are_deferred_to_entry_validation() {
    let mut module = color_module("derived");
    specialize(&mut module, &FunctionConstantValues::new()).unwrap();
    assert!(matches!(
        module.entries[0].outputs[1].binding,
        crate::ir::StageBinding::RenderTargetGlobal { .. }
    ));
}

#[test]
fn color_location_validation_does_not_restrict_vertex_varyings() {
    let mut module = color_module("8");
    module.entries[0].stage = Stage::Vertex;
    for output in &mut module.entries[0].outputs {
        let crate::ir::StageBinding::RenderTarget { index, .. } = output.binding else {
            panic!("expected a color location");
        };
        output.binding = crate::ir::StageBinding::Location {
            location: index,
            interpolation: None,
        };
    }
    specialize(&mut module, &FunctionConstantValues::new()).unwrap();
}

#[test]
fn disabled_builtin_inputs_read_as_zero_for_both_condition_polarities() {
    for (condition, disabled) in [("flag", 0), ("!flag", 1)] {
        let source = format!(
            r#"
                constant bool flag [[function_constant(0)]];
                fragment uint frag(uint sid [[sample_id, function_constant({condition})]]) {{
                    return sid;
                }}
            "#
        );
        let mut module = crate::msl::parse_msl(&source).unwrap();
        let input = &module.entries[0].inputs[0];
        assert_eq!(input.condition.unwrap().negated, condition == "!flag");
        assert!(input.gate.is_none());

        let mut values = FunctionConstantValues::new();
        values
            .set_index(0, MTL_DATA_TYPE_BOOL, &[disabled])
            .unwrap();
        specialize(&mut module, &values).unwrap();
        let entry = &module.entries[0];
        assert!(entry.inputs.is_empty());
        let block = &module.functions[entry.function].blocks[0];
        assert!(block.instructions.iter().any(|inst| matches!(
            &inst.kind,
            InstructionKind::Store { value, .. } if *value == Operand::u32(0)
        )));
    }
}

#[test]
fn msl_conditional_builtin_parameter_compiles_with_function_constant() {
    let source = r#"
        constant bool has_base_vertex_instance [[ function_constant(4) ]];
        struct Out { float4 pos [[ position ]]; };
        vertex Out vert(
            uint vid [[ vertex_id ]],
            uint base [[ base_vertex, function_constant(has_base_vertex_instance) ]]
        ) {
            if (has_base_vertex_instance) {
                vid = vid - base;
            }
            Out o;
            o.pos = float4(float(vid), 0.0, 0.0, 1.0);
            return o;
        }
    "#;
    // Also verify reflection sees the condition even when unused in the body.
    let attr_only = r#"
        constant bool has_base_vertex_instance [[ function_constant(4) ]];
        struct Out { float4 pos [[ position ]]; };
        vertex Out vert(
            uint vid [[ vertex_id ]],
            uint base [[ base_vertex, function_constant(has_base_vertex_instance) ]]
        ) {
            Out o;
            o.pos = float4(float(vid), 0.0, 0.0, 1.0);
            return o;
        }
    "#;
    let parsed = crate::msl::parse_msl(attr_only).unwrap();
    let reflected = crate::entry_function_constants(&parsed);
    assert_eq!(reflected.len(), 1);
    assert_eq!(reflected[0].len(), 1);
    assert_eq!(reflected[0][0].index, 4);

    // Condition == false prunes BaseVertex, so a device without DrawParameters compiles cleanly.
    let mut disabled = FunctionConstantValues::new();
    disabled
        .set_index(4, crate::MTL_DATA_TYPE_BOOL, &[0])
        .unwrap();
    let no_draw_params = TargetProfile::vulkan_1_3();
    assert!(!no_draw_params.shader_draw_parameters);
    let translated_disabled = crate::translate_msl_specialized(
        source,
        &[],
        &no_draw_params,
        &crate::PassPipeline::default(),
        &disabled,
    )
    .unwrap();
    assert_eq!(translated_disabled.entries.len(), 1);
    assert!(!translated_disabled.entries[0].words.is_empty());

    // Condition == true requires DrawParameters: rejected without it, accepted with it.
    let mut enabled = FunctionConstantValues::new();
    enabled
        .set_index(4, crate::MTL_DATA_TYPE_BOOL, &[1])
        .unwrap();
    assert!(
        crate::translate_msl_specialized(
            source,
            &[],
            &no_draw_params,
            &crate::PassPipeline::default(),
            &enabled,
        )
        .is_err()
    );
    let mut with_draw_params = TargetProfile::vulkan_1_3();
    with_draw_params.shader_draw_parameters = true;
    let translated_enabled = crate::translate_msl_specialized(
        source,
        &[],
        &with_draw_params,
        &crate::PassPipeline::default(),
        &enabled,
    )
    .unwrap();
    assert_eq!(translated_enabled.entries.len(), 1);
    assert!(!translated_enabled.entries[0].words.is_empty());
}
