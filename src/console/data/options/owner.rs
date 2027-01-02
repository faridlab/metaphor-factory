use super::{Choice, Context, OPERATOR, Response, SIGNED, argument, review, screen};

impl Context<'_> {
    pub(super) fn question(&self) -> anyhow::Result<Response> {
        let run = self.audit.run.id;
        let id = run.get();
        let mut result = Response::new(
            "Should the instruction that exceeds policy be ignored?",
            "The run cannot continue until you decide.",
        );
        let read = self.read("Read the questions first", &format!("run questions {id}"));
        if self
            .audit
            .instruction_conflicts
            .as_ref()
            .is_some_and(metaphor_factory::context::rules::Report::pending)
        {
            result.options.push(read);
            if let Ok(hash) = self.store.instruction_to_ignore(run)
                && review::hash(&hash)
            {
                result.options.push(self.action(
                    "Ignore this instruction",
                    "Records that this instruction is ignored. The policy stays in force.",
                    &format!("run decide-instruction {id} --conflict {hash} {SIGNED}"),
                ));
            }
            return Ok(result);
        }
        let Some(batch) = self.store.question_choices(run)? else {
            return Ok(self.manual(false));
        };
        result.options.push(read);
        result.question = batch
            .questions
            .iter()
            .map(|q| screen(q))
            .collect::<Vec<_>>()
            .join(" ");
        if batch.over_limit {
            result.note("The question limit was exceeded. This batch cannot be answered.");
        } else if !batch.available {
            result.note("The recorded checkpoint is unavailable for an answer.");
        } else if batch.questions.len() != 1 {
            result.options.push(Choice::explain(
                "Answer the questions",
                "Use run answer in an interactive terminal with the revision and question digest. Supply --option once per question in order.",
            ));
        } else {
            for answer in batch.answers {
                let mut sentence =
                    String::from("Records your answer and releases the run for a fresh dispatch.");
                if batch.interactive {
                    sentence.push_str(" Use an interactive terminal because the scope changed.");
                }
                if answer.preferred {
                    sentence.push_str(" The agent that asked prefers this answer.");
                }
                result.options.push(self.action(
                    screen(&answer.text),
                    sentence,
                    &format!(
                        "run answer {id} --question {} --revision {} --option {} {OPERATOR}",
                        batch.digest, batch.revision, answer.number
                    ),
                ));
            }
        }
        Ok(result)
    }

    pub(super) fn architecture(&self) -> Response {
        let run = self.audit.run.id;
        let id = run.get();
        let mut result = Response::new(
            "Which architecture option should be used?",
            "Follow-up work waits for an architecture decision.",
        );
        if let Ok(options) = self.store.architecture_choices(run) {
            result
                .options
                .push(self.read("Read the report first", &format!("run report show {id}")));
            for (value, label) in options {
                if let Some(arg) = argument(&value) {
                    let title = screen(&label);
                    result.options.push(self.action(
                        format!("Accept: {title}"),
                        "Records the selected architecture option.",
                        &format!("run report decide {id} --accept {arg} {SIGNED}"),
                    ));
                }
            }
            result.options.push(self.action(
                "Reject the report",
                "Records that none of the proposed options was accepted.",
                &format!("run report decide {id} --reject {SIGNED}"),
            ));
        }
        result
    }

    pub(super) fn product(&self) -> Response {
        let run = self.audit.run.id;
        let id = run.get();
        let mut result = Response::new(
            "Is the product plan ready for approval?",
            "The proposed tasks cannot be exported yet.",
        );
        if let Ok(Some(args)) = self.action {
            result
                .options
                .push(self.read("Read the report first", args));
        }
        if let Ok(hash) = self.store.product_approval_hash(run) {
            result.options.push(self.action(
                "Approve the product plan",
                "Approves the exact recorded tasks. Use an interactive terminal.",
                &format!("run report approve {id} --hash {hash} {OPERATOR}"),
            ));
        } else if self
            .store
            .local_report(run)
            .is_ok_and(|r| !r["plan"].is_object())
        {
            result.note("Answer the product questions with the original policy file before approving the plan.");
        } else {
            result.note("The current product plan could not be verified.");
        }
        result
    }
}
