use tuning_campaign_support::transport;

/// Runs the case `name` of the [`fresh_tuning_test!`] in `module` in a fresh
/// child.
pub(crate) fn fresh_tuning_process(name: &str, module: &str) -> Result<(), String> {
    fresh_tuning_process_with_env(name, module, &[])
}

/// [`fresh_tuning_process`] with extra environment variables for the child.
#[allow(dead_code)]
pub(crate) fn fresh_tuning_process_with_env(
    name: &str,
    module: &str,
    env: &[(&str, String)],
) -> Result<(), String> {
    transport::run_libtest_child(module, "fresh_tuning_process_child", &name, env)
}

macro_rules! fresh_tuning_test {
    ($($name:ident, $body:block),+) => {
        $(
            #[test]
            fn $name() {
                support::fresh_tuning_process(stringify!($name), module_path!()).unwrap();
            }
        )+

        #[test]
        fn fresh_tuning_process_child() {
            use tuning_campaign_support::transport;
            let Some(case) =
                transport::child_case::<String>().expect("fresh-process protocol is valid")
            else {
                return;
            };
            match case.as_str() {
                $(stringify!($name) => $body,)+
                name => panic!("unknown fresh-process case {name}"),
            }
            transport::write_result_line(std::io::stdout(), &())
                .expect("structured result is written");
        }
    };
}

pub(crate) use fresh_tuning_test;
