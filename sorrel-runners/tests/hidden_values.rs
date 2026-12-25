//! What the host resolved is in no output, neither live nor in the end.
#![cfg(unix)]

use std::collections::BTreeMap;

use sorrel_runners::*;

#[derive(Default)]
struct Seen(String);

impl Observer for Seen {
    fn output(&mut self, _: OutputStream, text: &str) {
        self.0.push_str(text);
    }
}

#[test]
fn nothing_of_a_secret_is_shown() {
    let mut job = Job::shell(
        "job",
        Shell::Sh,
        "printf 'MY_TOKEN=%s\n' \"$KEY\"; echo \"$OTHER\"",
        None,
    );
    let secret = ObjectRef::new("SecretRef", "secret_key");
    job.env.insert(
        "KEY".to_owned(),
        EnvValue::SecretRef {
            secret: secret.clone(),
        },
    );
    let mut bundle = JobBundle::single("bundle", job);
    bundle.secret_refs.push(secret);
    for capability in ["secret.read", "secret.inject"] {
        bundle.required_capabilities.push(capability.to_owned());
    }
    struct Allow;
    impl CorePermissionEvaluator for Allow {
        fn evaluate(
            &self,
            principal: &PrincipalContext,
            action: &str,
            resource: &ObjectRef,
        ) -> PolicyDecision {
            PolicyDecision::allow(action, principal.clone(), resource.clone(), "test")
        }
    }
    let env = BTreeMap::from([
        ("KEY".to_owned(), "first\nsecond\nthird".to_owned()),
        ("OTHER".to_owned(), "of no job".to_owned()),
    ]);
    let mut seen = Seen::default();
    let result = LocalProcessRunner::default_local()
        .run_observed(&bundle, &Allow, &env, &mut seen)
        .unwrap();
    assert!(!result.jobs[0].stdout.contains("second"), "{result:?}");
    assert!(!result.jobs[0].stdout.contains("of no job"), "{result:?}");
    assert!(result.jobs[0].stdout.starts_with("MY_TOKEN="));
    assert_eq!(seen.0, result.jobs[0].stdout);
}
