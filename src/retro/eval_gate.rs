use super::{
    Summary, evidence,
    model::{Kind, Proposal},
    operations::{Operations, Status},
};
use crate::{
    eval::{Budget, Gate},
    ledger,
};
use std::path::Path;

pub(super) fn filter<'a>(
    cwd: &Path,
    current: &str,
    previews: Vec<(&'a Proposal, String)>,
    today: u64,
    public_ledger: &mut String,
    summary: &mut Summary,
    operations: &mut Operations,
) -> Result<(Vec<&'a Proposal>, Budget), String> {
    let ids: Vec<_> = previews
        .iter()
        .filter(|(proposal, _)| proposal.op != Kind::Renew)
        .map(|(proposal, _)| proposal.id.as_str())
        .collect();
    let gate = Gate::new(cwd, current, &ids)?;
    let mut accepted = Vec::new();
    let mut budget = Budget::retro();
    for (proposal, candidate) in previews {
        if proposal.op == Kind::Renew {
            accepted.push(proposal);
            continue;
        }
        let outcome = gate
            .as_ref()
            .map(|gate| gate.compare(&proposal.id, &candidate, &mut budget))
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
            operations.add(cwd, today, proposal, Status::EvalWorse)?;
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
    Ok((accepted, budget))
}
