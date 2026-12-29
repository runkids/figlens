import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { Plugin } from '@opencode/plugin';
import { createAdapter, indexGrant } from './adapter.mjs';
import { registerReview } from './review-rpc.mjs';
import { operationRpc, reviewRpc } from './rpc.mjs';
import { WorkflowAuthorizationError } from '../pi/workflow.mjs';
import { Targets, check, checkInput, failure, notice, reminder } from '../pi/stale.mjs';

const string = maxLength => ({ type: 'string', minLength: 1, maxLength });
const selection = { file: string(4096), frame: string(200) };
// A directory add cursor is `d1.<16 hex>.` plus its last canonical path in hex: 20 + 2 * PATH_MAX (4096).
// shortcut: Windows long paths can exceed PATH_MAX; raise this if such a cursor is ever refused.
const DIR_CURSOR = 20 + 2 * 4096;
const object = (properties, required = []) => ({ type: 'object', properties, required, additionalProperties: false });
const texts = maxItems => ({ type: 'array', items: string(2000), maxItems });
const bool = { type: 'boolean' }, path = string(4096), id = string(200);
// An exact instance sublayer id has up to expand::MAX_DEPTH (256) segments of at most 23 bytes, as src/search/store.rs bounds it.
const node = string((256 + 1) * 23);
// The figlens MCP index, jobs, search, usages, diff, changes, watch, inspect and models tools, run as the same CLI commands.
const pixel = { type: 'integer', minimum: 0 };
const CLI_TOOLS = [
  ['index', 'Local workspace indexes for search, as the figlens MCP index tool. prepare registers file (or a project workspace) and with scope builds exactly that stored scope (0:0 is the whole file, but one search reads at most 100,000 layers, so give a larger file a page or frame), returning workspaceId and the finished job; status reports sources and storage; add, remove, relocate, refresh, rebuild and clear_cache manage sources and indexes; track starts recording the changes of one scope with a baseline build and untrack stops it, keeping its history; embed runs the configured local model (figlens_models) over published scopes for semantic search, as jobs (mode_unavailable without a profile); visual renders one published scope (scope required) for image search and embeds it with a configured vision profile, as a job; reset deletes this workspace database only after the user asked for it. A directory file registers 10 files per call and returns nextCursor; pass it as cursor for the next page; the CLI path refuses gs://. Errors carry recovery steps; recreation (replaceUnavailable) needs the user\'s confirmation.',
    { action: { enum: ['prepare', 'status', 'add', 'remove', 'relocate', 'refresh', 'rebuild', 'track', 'untrack', 'embed', 'visual', 'clear_cache', 'reset'] },
      file: path, workspace: path, workspaceId: id, sourceId: id, scope: node, requestId: id, storage: path, replaceUnavailable: bool, cursor: string(DIR_CURSOR) }, ['action']],
  ['jobs', 'Status or cancellation of an index job by its jobId, as the figlens MCP jobs tool.',
    { action: { enum: ['status', 'cancel'] }, jobId: id, storage: path }, ['action', 'jobId']],
  ['search', 'Ranked text, semantic, visual or hybrid search, as the figlens MCP search tool. An image query takes an authorized local PNG (image) or stored node render (imageRef), optionally cropped. Give file for queries without an image, or workspaceId for prepared text/model/visual layers; index visual builds the image layer. Results carry exact ref.nodeId for figlens_inspect, matches and coverage; sources not ready list the index call that prepares them.',
    { file: path, workspaceId: id, sourceId: id, storage: path, query: string(2000), node, type: id,
      limit: { type: 'integer', minimum: 1, maximum: 200 }, cursor: string(4096), includeHidden: bool, includeInternal: bool,
      // An image search: one local PNG or one stored node render, optionally cropped; visual only with an image.
      image: path, imageRef: object({ sourceId: id, snapshotId: id, nodeId: node }, ['sourceId', 'snapshotId', 'nodeId']),
      crop: object({ x: pixel, y: pixel, width: pixel, height: pixel }, ['x', 'y', 'width', 'height']),
      mode: { enum: ['text', 'semantic', 'hybrid', 'visual'] } }],
  // A usages target and scope take any id an index stores, as src/search/usages.rs validates them.
  ['usages', 'Exact relations of one node or resource in one stored scope, as the figlens MCP usages tool: give file to read a .fig now, or workspaceId to read its prepared index of scope. direction in (default) lists what points at it, out what it points at, with library {kind, namespace, key} on a use of a cached library copy. Results carry exact refs, coverage and a snapshotId; a changed source is source_stale. With workspaceId, library {kind, namespace, key} (from an out result) instead of node or resource lists the layers in every visible source whose cached copy uses that library component, style or variable. Without namespace it lists only copies naming none and is never complete. Its definition stays unresolved unless library.definition {sourceId, snapshotId, nodeId}, an exact ref an earlier reply gave, selects one: then it is reported selected with keyEvidence unverified, and each use\'s definitionMatch compares its cached copy with it: equal (same fingerprint, not proof the library published it), definition_mismatch or unknown. It asks read on the definition\'s source as well as the sources it reads.',
    { file: path, workspaceId: id, sourceId: id, storage: path, node, resource: node, scope: node, relation: string(200),
      library: object({ kind: { enum: ['component', 'style', 'variable'] }, namespace: node, key: node,
        definition: object({ sourceId: id, snapshotId: id, nodeId: node }, ['sourceId', 'snapshotId', 'nodeId']) }, ['kind', 'key']),
      direction: { enum: ['in', 'out'] }, snapshotId: id, includeHidden: bool, limit: { type: 'integer', minimum: 1, maximum: 200 }, cursor: string(4096) }],
  ['diff', 'What changed between two saved revisions of a design (old, file), as the figlens MCP diff tool: layers match by exact id and type only, unknown means a side stopped or left that layer unexpanded, not removed. Page with nextCursor for the same pair and node.',
    { old: path, file: path, node, limit: { type: 'integer', minimum: 1, maximum: 500 }, cursor: string(4096) }, ['old', 'file']],
  ['changes', 'Recorded design changes of the scopes index track follows, as the figlens MCP changes tool; never writes or builds. A query subscription\'s subscriptionId pages its stored search evaluations instead, with no revision pages: evaluation current, current_for_index (the file changed since that index: refresh, then evaluate), pending, or unavailable (also when its evaluation at this publication failed, with that reason); a stored evaluation too large or damaged to page fails with a recovery that acks past it. Pages revisions oldest first after cursor, else after subscriptionId\'s or consumer\'s checkpoint, else from the oldest kept; each changes revision\'s impact summarizes the layers its changes reach (null before it was recorded); revision pages one revision\'s changed nodes, then its impact\'s listed layers, each marked by entry; limit is 1-50 revisions, or 1-500 entries with revision. tracking says when a scope needs refresh to record a change; event_gap means retention deleted unread revisions: follow its recovery.',
    { workspaceId: id, sourceId: id, scope: node, consumer: string(128), subscriptionId: id, cursor: string(4096), revision: id,
      limit: { type: 'integer', minimum: 1, maximum: 500 }, storage: path }, ['workspaceId']],
  ['watch', 'Watching tracked scopes, change consumers and subscriptions, as the figlens MCP watch tool. start holds a lease on a tracked scope (sourceId when the workspace has several) for this session: the workspace\'s shared runner refreshes it on each save, so figlens_changes shows new revisions without an index call; it asks read on every registered design (its runner also evaluates saved questions reaching other designs) and edit on the workspace. A requestId replays this session\'s live or pending start and reports its ended lease (kept 1 h, newest 1024), never restarting it; the same requestId with other arguments is refused. stop ends a lease this session started (leaseId); deleting the session or unloading the plugin ends them all and logs any release it could not confirm. status lists the workspace\'s leases and runner, read-only. ack moves a consumer\'s checkpoint (same sourceId and scope), or a subscription\'s (subscriptionId), to the nextCursor of the last figlens_changes page it handled. An older cursor normally leaves it, so a retry is safe; a cursor issued before retention deleted revisions it had not passed is event_gap and writes nothing: follow its recovery. A current recovery cursor moves a checkpoint behind such a deletion back to it, so the kept revisions replay; advanced is true only for forward progress, and the returned checkpoint is the one held. subscribe follows a source, scope or exact node (never a same-name layer: target_missing or identity_uncertain) from now, with its own checkpoint; owner makes it temporary for that task. subscribe with query (and type) saves a search of one source\'s scope instead and stores its top-50 evaluation, and evaluate (no sourceId: it evaluates the subscription\'s own source) stores a newer one after a publication, and a watch lease on that scope makes its runner store it unasked (unavailable evaluation_too_large past 128 KiB), and figlens_changes only reads them; delta refs, rankChanged\'s too (with from and to), are exact sourceId/snapshotId/nodeId, rankChanged is null when rankComparable is false, and nodes compare by sourceId, which relocate keeps. sources (visible, resolved now, or comma-separated sourceIds, at most 10) instead of sourceId saves the search, or a library question (library {kind, namespace, key, definition}; read is also asked on the definition\'s source), over that fixed set: causes name members with new bytes in delta.changedSourceIds, a library question lists its uses\' definitionMatch and never follows transitive dependencies (coverage.transitive not_followed; delta.notFollowedSourceIds names changed members holding no use), a caller who cannot see every member reads it as unknown, and removing a member disables it (disabled.reason source_removed; a damaged set reads sources_unreadable: unsubscribe, then subscribe again). list shows visible subscriptions; unsubscribe removes one (or an owner\'s temporary ones) and forget a consumer\'s raw checkpoints; neither untracks.',
    { action: { enum: ['start', 'stop', 'status', 'ack', 'subscribe', 'evaluate', 'list', 'unsubscribe', 'forget'] }, workspaceId: id, consumer: string(128), cursor: string(4096),
      sourceId: id, scope: node, subscriptionId: id, node, query: string(2000), type: id, sources: string(4096),
      library: object({ kind: { enum: ['component', 'style', 'variable'] }, namespace: node, key: node,
        definition: object({ sourceId: id, snapshotId: id, nodeId: node }, ['sourceId', 'snapshotId', 'nodeId']) }, ['kind', 'key']),
      owner: string(128), after: id, leaseId: id, requestId: id, storage: path },
    ['action', 'workspaceId']],
  ['models', 'Local model profiles, as the figlens MCP models tool: bge-m3 (text) for semantic and hybrid search, and siglip-base (image) for the vision layer of visual search. list shows the documented profiles with model, revision, license and the files each needs; status reports each configured profile ready or unavailable with the reason, or the setup steps when none is configured; configure checks a model directory the user already downloaded against pinned SHA-256 digests, starts the figlens-embed shipped beside figlens once offline and records the profile; remove forgets the profile and keeps its files. Nothing is downloaded and no design text or image leaves the machine. configure asks read on modelDir and each pinned file it names; configure and remove ask edit on the figlens config root that records profiles.',
    { action: { enum: ['list', 'status', 'configure', 'remove'] }, profile: id, modelDir: path }, ['action']],
  ['inspect', 'Compact expanded node summary of a .fig node or exact instance sublayer, as the figlens MCP inspect tool.',
    { file: path, node, depth: { type: 'integer', minimum: 0, maximum: 10 }, images: bool, states: bool, flat: bool, fullText: bool, colors: bool, compareVariant: node, compare: node }, ['file', 'node']],
];
const result = data => {
  const text = JSON.stringify(data, null, 2);
  if (Buffer.byteLength(text) > 4 * 1024 * 1024) throw new Error('Result exceeds 4 MiB. Request a smaller page.');
  // OpenCode refuses a structured output from a tool that declares no output schema.
  return { content: [{ type: 'text', text }], metadata: { figlens: true } };
};

export default Plugin.define({ id: 'figlens', async setup(ctx) {
  const adapter = createAdapter(ctx, import.meta.url);
  const registrations = [];
  registrations.push(await ctx.mcp.transform(adapter.configureMcp));
  const skillPath = fileURLToPath(new URL('../skills/figlens/SKILL.md', import.meta.url));
  const skill = await readFile(skillPath, 'utf8');
  registrations.push(await ctx.skill.transform(editor => {
    if (!editor.list().some(item => item.name === 'figlens')) editor.add({
      id: 'figlens', name: 'figlens', description: 'Read local Figma designs, plan and implement screens, and review reusable mappings.',
      path: skillPath, content: skill,
    });
  }));
  registrations.push(await registerReview(ctx, adapter));
  const operations = await ctx.rpc.register(operationRpc, { run: async (input, call) => {
    try { return await adapter.operation(input, call.signal); }
    catch (failure) {
      const error = failure instanceof WorkflowAuthorizationError ? failure.cause : failure;
      if (call.signal.aborted || error?.name === 'AbortError' || error?._tag === 'Permission.DeclinedError') return call.error('cancelled', 'Operation cancelled; reload the stored state before retrying.', null);
      if (error?._tag === 'Tool.Error') return call.error('permission_denied', error.message, null);
      return call.error('storage_error', error?.message ?? String(error), null);
    }
  } });
  registrations.push(operations);
  registrations.push(await ctx.command.transform(editor => editor.add({ name: 'figlens',
    description: 'Plan or implement a design, select a scope or review component mappings: open, preview, plan, yolo, frame, map, review, status, close, help', execute: async input => {
      const text = input.prompt.text.trim();
      if (text === 'review' || text === 'frame') {
        await adapter.scope(input.sessionID);
        await ctx.session.wait({ sessionID: input.sessionID });
        await operations.events.emit('manual', { sessionID: input.sessionID, action: text });
        await ctx.session.synthetic({ sessionID: input.sessionID, resume: false,
          text: `figlens ${text}: use the active native TUI dialog. Noninteractive clients leave mappings and selection unchanged.` });
      } else await adapter.commandHandler(input);
    },
  })));
  registrations.push(await ctx.tool.transform(editor => {
    editor.add({ name: 'figlens_preview', description: 'Start a local interactive viewer for a .fig file and optional node. Returns the server loopback URL; may write render cache. Preserves the old viewer on failure. Never changes selection or mappings.',
      input: object({ file: string(4096), node: string(200) }, ['file']),
      options: { codemode: false },
      execute: async ({ file, node }, call) => result(await adapter.preview(await adapter.scope(call.sessionID, call.signal), file, node)),
    });
    editor.add({ name: 'figlens_bindings', description: 'Read component mappings, evidence and current variants. Supply file and frame together for a temporary override; omit both for the manual selection. Read-only, never approves. Paginate using nextOffset.',
      input: object({ ...selection, offset: { type: 'integer', minimum: 0 }, limit: { type: 'integer', minimum: 1, maximum: 50 } }),
      options: { codemode: false },
      execute: async (input, call) => {
        const current = await adapter.scope(call.sessionID, call.signal);
        return result(await current.flow.bindings(input, current.signal));
      },
    });
    editor.add({ name: 'figlens_propose_bindings', description: 'Record 1–20 reusable component mappings as pending for /figlens review. No approval tool exists. Supply file and frame together for this call only. Checks are agent-reported; human approval and compilation remain separate.',
      input: object({ ...selection, proposals: { type: 'array', minItems: 1, maxItems: 20, items: object({
        instance: string(200), target: reviewRpc.methods.review.input.properties.target,
        dependencies: texts(20), rationale: string(2000), checks: texts(20), issues: texts(10),
      }, ['instance', 'target', 'rationale']) } }, ['proposals']),
      options: { codemode: false },
      execute: async (input, call) => {
        const current = await adapter.scope(call.sessionID, call.signal);
        return result(await current.flow.propose(input, current.signal));
      },
    });
    // An MCP server already serves these tools unless the user's figlens server is disabled or dropped.
    if (!adapter.cliPath) return;
    for (const [name, description, properties, need] of CLI_TOOLS) editor.add({ name: `figlens_${name}`, description,
      input: object(properties, need), options: { codemode: false },
      execute: async (input, call) => result(await adapter.cli(await adapter.scope(call.sessionID, call.signal), name, input)),
    });
  }));
  // Reset and recreation through the MCP index tool ask the same host permission as the CLI path.
  registrations.push(await ctx.tool.hook('execute.before', async call => {
    // On the CLI path figlens_index asks inside adapter.cli; a server named figlens would match it here too.
    const grant = !adapter.cliPath && call.tool === `${adapter.mcpName}_index` && indexGrant(call.input ?? {});
    if (grant) await (await adapter.scope(call.sessionID)).authorize('figlens_index', [grant]);
  }));
  // Watch targets each session subscribed to or acknowledged, held in memory: after an OpenCode restart a session
  // is checked again from its next subscribe or ack. On the CLI path the check is adapter.cli's changes, asking the
  // same read and bash permissions as the agent's own call; an MCP server's --root folders are not visible here,
  // so through MCP the session is only reminded to call changes itself.
  const watched = new Map(), notes = new Map();
  registrations.push(await ctx.tool.hook('execute.after', call => {
    const targets = watched.get(call.sessionID) ?? new Targets();
    if (targets.observe(call.tool, call.input, call.result?.content, call.status !== 'completed')) watched.set(call.sessionID, targets);
  }));
  registrations.push(await ctx.session.hook('prompt', async input => {
    notes.delete(input.sessionID);
    const targets = watched.get(input.sessionID);
    if (!targets?.list.length) return;
    let text = reminder(targets.list);
    if (adapter.cliPath) {
      // One check at a time, so at most one read permission question is open while the deadline runs; each
      // scope carries the batch signal, so the deadline also stops its CLI child.
      text = notice(await check(targets.turn(), async (target, signal) => {
        try { return await adapter.cli(await adapter.scope(input.sessionID, signal), 'changes', checkInput(target)); }
        catch (error) { throw error.cause?.stderr ? failure(error.cause.stderr) : error; }
      }, adapter.signal, { parallel: 1 }), targets.dropped);
    }
    if (text) notes.set(input.sessionID, text);
  }));
  // The note stays in each model call of that prompt's turn; the next prompt checks again.
  registrations.push(await ctx.session.hook('context', input => {
    const text = notes.get(input.sessionID);
    if (text) input.system.push({ type: 'text', text });
  }));
  const events = (async () => {
    try {
      for await (const event of ctx.event.subscribe({ types: ['session.deleted'], signal: adapter.signal })) {
        watched.delete(event.data.sessionID);
        notes.delete(event.data.sessionID);
        await adapter.close(event.data.sessionID);
      }
    } catch (error) {
      if (!adapter.signal.aborted) { console.error('figlens session cleanup stream failed:', error); await adapter.dispose(); }
    }
  })();
  return async () => {
    try { await adapter.dispose(); }
    finally {
      await events;
      for (const registration of registrations.reverse()) await registration.dispose();
    }
  };
} });
