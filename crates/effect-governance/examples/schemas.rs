//! Prints the JSON Schema of every effect governance contract type.
use semwright_effect_governance::*;

fn main() -> Result<()> {
    let schemas = serde_json::json!({
        "contract_version": EFFECT_CONTRACT_VERSION,
        "canonical": "semwright-json-v1",
        "api_schema": schemars::schema_for!(ApiSchema),
        "state_tree": schemars::schema_for!(StateTree),
        "effect_op": schemars::schema_for!(EffectOp),
        "effect_plan": schemars::schema_for!(EffectPlan),
        "approval_group": schemars::schema_for!(ApprovalGroup),
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&schemas)
            .map_err(|e| ContractError::Invalid(e.to_string()))?
    );
    Ok(())
}
