{{#if mixed}}Spawned {{count}} background agent{{#unless singular}}s{{/unless}}.{{scheduleFailureSummary}}{{else}}{{#if singleCall}}Spawned agent `{{agentId}}` (job `{{jobId}}`).{{else}}Spawned {{count}} background agent{{#unless singular}}s{{/unless}} using {{agentLabel}}.{{scheduleFailureSummary}}{{/if}}{{/if}}
{{#if showListing}}{{#each started}}- `{{agentId}}` (job `{{jobId}}`)
{{/each}}{{/if}}
{{#if lifecycle}}
Process-local job IDs; results expire ~30s delivered/~5min unconsumed. Read output/transcripts: `agent://<id>` / `history://<id>`.{{#if ircEnabled}} Message: `write agent://<id>`.{{/if}}
{{/if}}
