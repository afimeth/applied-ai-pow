# 03 · Local model eval

A cheap eval for deciding which local model gets coding work. It has 13 small tasks in Java, Rust and JS. Each answer is compiled and tested by the real toolchain, and the model gets one repair turn with the compiler or test output.

| model alias | pass@1 | after 1 repair | wall time |
|---|---|---|---|
| coder | 12/13 | 12/13 | 935 s |
| brain | 11/13 | 12/13 | 79 s |
| vllm-4b | 8/13 | 10/13 | 75 s |

Per-task results are in `results/*.json`, and `run3.log` is one full run.

Reading: on these tasks `brain` matches `coder` after one repair at about 12× less wall time, which makes it the cheaper candidate for small coding jobs.

**Limits.** 13 tasks is a smoke test, not a benchmark. Greedy decoding, a single run per model, no confidence intervals. Aliases are served by an OpenAI-compatible local endpoint (`N4_URL`).

```sh
N4_URL=http://127.0.0.1:8795 python3 eval.py coder brain
```
