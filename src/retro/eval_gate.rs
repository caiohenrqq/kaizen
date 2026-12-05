use super::{
    Summary, evidence,
    model::{Kind, Proposal},
};
use crate::{eval::Gate, ledger};
use std::path::Path;

pub(super) fn filter<'a>(
    cwd: &Path,
    current: &str,
    previews: Vec<(&'a Proposal, String)>,
    today: u64,
    public_ledger: &mut String,
    summary: &mut Summary,
) -> Result<Vec<&'a Proposal>, String> {
    let ids: Vec<_> = previews
        .iter()
        .map(|(proposal, _)| proposal.id.as_str())
        .collect();
    let mut gate = Gate::new(cwd, current, &ids)?;
    let mut accepted = Vec::new();
    for (proposal, candidate) in previews {
        let outcome = gate
            .as_mut()
            .map(|gate| gate.compare(&proposal.id, &candidate))
            .transpose()?
            .unwrap_or_default();
        let id = &proposal.id;
        let decision = if let Some(reason) = &outcome.worse {
            let hash = evidence::hash(
                cwd,
                &format!("{}\n{today}\n{id}\n{candidate}", ledger::EVAL_WORSE),
            )?;
            ledger::Row {
                day: today,
                hash: &hash,
                verdict: ledger::EVAL_WORSE,
                rule: id,
                summary: reason,
            }
            .append(public_ledger)?;
            "dropped (eval worse)"
        } else if outcome.inconclusive {
            "inconclusive (too few valid eval runs)"
        } else if outcome.budget_stopped {
            "not evaluated (eval budget stopped)"
        } else if outcome.counts.is_empty() {
            "not evaluated (no tagged scenario)"
        } else {
            "accepted"
        };
        let trial = if outcome.worse.is_none()
            && (outcome.inconclusive || outcome.budget_stopped)
            && matches!(proposal.op, Kind::Add | Kind::Reword)
        {
            ", ships as a trial"
        } else {
            ""
        };
        summary
            .public
            .push(format!("- Eval {id}.{} {decision}{trial}", outcome.counts));
        if outcome.worse.is_none() {
            accepted.push(proposal);
        }
    }
    Ok(accepted)
}
