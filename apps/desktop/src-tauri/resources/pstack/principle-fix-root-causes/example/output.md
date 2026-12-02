Adding a spinner treats the symptom, not the cause. First find out:

- Why is it slow? (large bundle? slow API? poor caching?)
- Is it consistently slow or intermittent?
- What's the actual bottleneck?

Fix the root cause (optimize the API, split the bundle, cache results) then a spinner becomes optional polish.
