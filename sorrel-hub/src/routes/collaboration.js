/**
 * Collaboration convenience routes for CLI / agents.
 *
 * Mental model: Hub owns proposals + reviews; companions (CLI, hub-web) call
 * these endpoints rather than inventing Hub-local permission logic.
 */

import { HttpError, readJsonBody, sendJson, sendMethodNotAllowed } from '../http.js';
import { StoreNotFoundError } from '../store.js';
import { assertCoreAccess, assertCollectionRead, assertCollectionWrite, filterCollection, projectScope } from '../policy-guard.js';
import { LANE_SUBMIT } from '../proposal-integration.js';
import { createProposal } from '../proposal-mutations.js';

/**
 * POST /collaboration/lane-submit
 *
 * Creates (or reuses) an open proposal bound to a sync repo + source lane tip.
 * Idempotent when the same syncRepoId + sourceLane + sourceSnapshot already
 * has an open/draft proposal — returns that proposal instead of duplicating.
 */
export async function handleCollaborationRoute(request, response, context) {
  const { url } = context;
  const path = url.pathname.replace(/\/$/, '') || '/';

  if (path === '/collaboration/lane-submit') {
    if (request.method !== 'POST') {
      return sendMethodNotAllowed(response, ['POST']);
    }
    return await laneSubmit(request, response, context);
  }

  if (path === '/collaboration/proposal-summary') {
    if (request.method !== 'GET') {
      return sendMethodNotAllowed(response, ['GET']);
    }
    return await proposalSummary(response, context);
  }

  throw new HttpError(404, 'collaboration route not found', 'not_found');
}

async function laneSubmit(request, response, context) {
  const { store, session } = context;
  const body = await readJsonBody(request, context.limits.requestBodyBytes);

  if (!body || typeof body !== 'object' || Array.isArray(body)) {
    throw new HttpError(400, 'request body must be a JSON object', 'invalid_request_body');
  }

  const projectId = body.projectId;
  const sourceLane = body.sourceLane;
  const sourceSnapshot = body.sourceSnapshot;
  const title = body.title;
  const rawSyncRepoId = body.syncRepoId ?? body.repositoryId;
  if (rawSyncRepoId !== undefined && typeof rawSyncRepoId !== 'string') {
    throw new HttpError(400, 'syncRepoId must be a string', 'invalid_request_body');
  }
  const syncRepoId = rawSyncRepoId?.trim();

  if (typeof projectId !== 'string' || !projectId.trim()) {
    throw new HttpError(400, 'projectId is required', 'invalid_request_body');
  }
  if (typeof sourceLane !== 'string' || !sourceLane.trim()) {
    throw new HttpError(400, 'sourceLane is required', 'invalid_request_body');
  }
  if (typeof sourceSnapshot !== 'string' || !sourceSnapshot.trim()) {
    throw new HttpError(400, 'sourceSnapshot is required', 'invalid_request_body');
  }
  if (typeof title !== 'string' || !title.trim()) {
    throw new HttpError(400, 'title is required', 'invalid_request_body');
  }

  const normalized = { ...body, projectId: projectId.trim(), syncRepoId };
  normalized.repositoryId = body.syncRepoId !== undefined || store.getRepository(body.repositoryId)
    ? body.repositoryId : undefined;
  await assertCollectionWrite(context, 'proposals', normalized);
  await assertCoreAccess(context, 'proposal.read', projectScope(context, normalized.projectId));

  // As they are stored, so that the same request finds its proposal.
  const trimmed = (value) => (typeof value === 'string' ? value.trim() : value ?? undefined);
  const targetLane = trimmed(body.targetLane) ?? 'lane_main';
  const targetSnapshot = trimmed(body.targetSnapshot);
  const targetBranch = trimmed(body.targetBranch) ?? (targetLane === 'lane_main' ? 'main' : targetLane);
  // Prefer reusing an open/draft submission of the same lane tip and target.
  const existing = store
    .listProposals({
      projectId: projectId.trim(),
      syncRepoId,
      sourceLane: sourceLane.trim(),
    })
    .find(
      (proposal) =>
        proposal.syncRepoId === syncRepoId &&
        proposal.sourceSnapshot === sourceSnapshot.trim() &&
        proposal.targetLane === targetLane &&
        proposal.targetBranch === targetBranch &&
        // Others follow their source ref instead of being about this snapshot.
        proposal.metadata?.submittedVia === LANE_SUBMIT &&
        // Lanes of a stack ask for a review against exactly this state of the target.
        (body.exactTarget !== true ||
          proposal.targetSnapshot === targetSnapshot) &&
        (proposal.status === 'open' || proposal.status === 'draft'),
    );

  if (existing) {
    await assertCollectionRead(context, 'proposals', existing);
    sendJson(response, 200, {
      data: existing,
      reused: true,
    });
    return;
  }

  const open = body.open !== false;
  let proposal;
  try {
    proposal = createProposal({
      projectId: projectId.trim(),
      repositoryId: normalized.repositoryId,
      syncRepoId,
      title: title.trim(),
      description: body.description,
      authorPrincipal:
        session?.principal ?? body.authorPrincipal ?? { type: 'user', id: 'local' },
      sourceLane: sourceLane.trim(),
      targetLane,
      sourceSnapshot: sourceSnapshot.trim(),
      targetSnapshot,
      sourceBranch: body.sourceBranch ?? sourceLane.trim(),
      targetBranch,
      status: open ? 'open' : 'draft',
      policyRefs: body.policyRefs,
      grantRefs: body.grantRefs,
      policyDecisionRefs: body.policyDecisionRefs,
      auditEventRefs: body.auditEventRefs,
      metadata: {
        ...(body.metadata ?? {}),
        submittedVia: LANE_SUBMIT,
      },
    }, context);
  } catch (error) {
    if (error instanceof StoreNotFoundError) {
      throw new HttpError(404, error.message, error.code);
    }
    throw error;
  }

  sendJson(
    response,
    201,
    {
      data: proposal,
      reused: false,
    },
    {
      location: `/admin/proposals/${encodeURIComponent(proposal.id)}`,
    },
  );
}

async function proposalSummary(response, context) {
  const { store, url } = context;
  const projectId = url.searchParams.get('projectId') ?? undefined;
  const syncRepoId = url.searchParams.get('syncRepoId') ?? undefined;
  const proposals = await filterCollection(context, 'proposals', store.listProposals({ projectId, syncRepoId }));

  const byStatus = {};
  for (const proposal of proposals) {
    byStatus[proposal.status] = (byStatus[proposal.status] ?? 0) + 1;
  }

  sendJson(response, 200, {
    data: {
      total: proposals.length,
      byStatus,
      open: proposals.filter((p) => p.status === 'open' || p.status === 'draft'),
    },
  });
}
