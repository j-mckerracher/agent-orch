# Pstack model configuration format
# This bundled contract defines the format; it selects no models or budget.
# Installed package copies are read-only. Actual choices belong to the project copy.
# Missing project files or role lines keep the invoking skill's existing fallback.
# Write one active line per chosen role: the role name, a colon, then its value.
# Values are model IDs confirmed available in the current session, or the aliases
# auto and inherit-parent. Either alias runs that role on the parent model.
# Panel roles take comma-separated lists; one entry means one seat, including aliases.
# The cross-judge pool is a list of options from which best-of-n selects one judge.
# The budget declaration starts with a hash, space, budget, and colon, followed by
# the chosen label and reasoning level. It is data even though it starts with a hash.
# Budget labels and reasoning: unlimited/max, large/xhigh, medium/high, small/medium.
# Setup detects available models and confirms choices before writing the project copy.
# Supported single-model roles:
# feature, refactoring
# bug-fix
# perf-issue
# hillclimb
# judgment and prose
# hardest tasks
# explain-code explorer
# explain-code explainer
# parallel workers
# Supported panel roles:
# best-of-n runners
# architect runners
# adversarial-review reviewers
# Supported cross-judge pool:
# best-of-n cross-judge pool
