Get the data structure right first. Before writing logic:

1. Define core types: what is a notification? Who sends it? Who receives it?
2. Trace access patterns: is it 1:1 or fan-out? Real-time or batch?
3. Choose structures that match: queues, topics, or direct delivery?

Structure your data to support the dominant paths. Your logic will be simpler.
