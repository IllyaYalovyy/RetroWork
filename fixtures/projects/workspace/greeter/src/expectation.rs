/// The greeting used by the workspace's editor workflow.
pub struct GreetingExpectation(pub &'static str);

impl Default for GreetingExpectation {
    fn default() -> Self {
        Self("Hello, IDE!")
    }
}
