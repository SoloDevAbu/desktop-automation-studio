import { Background, Controls, MiniMap, ReactFlow, useReactFlow } from '@xyflow/react';
import type { NodeTypes } from '@xyflow/react';
import '@xyflow/react/dist/style.css';
import { useCallback, useState } from 'react';
import type { DragEvent } from 'react';
import { useEditor } from '../stores/editor.ts';
import type { StepEdge, StepNode } from '../stores/editor.ts';
import { NODE_TYPE_MIME } from './paletteGroups.ts';
import { StepNodeView } from './StepNodeView.tsx';

const NODE_TYPES: NodeTypes = { step: StepNodeView };
const DELETE_KEYS = ['Backspace', 'Delete'];
const FIT_VIEW = { padding: 0.25, maxZoom: 1 };
const EDGE_OPTIONS = { interactionWidth: 24 };
const MINIMAP_STYLE = { width: 132, height: 88 };

export function Canvas() {
  const nodes = useEditor((state) => state.nodes);
  const edges = useEditor((state) => state.edges);
  const { screenToFlowPosition } = useReactFlow<StepNode, StepEdge>();
  // Fit an existing workflow into view once; an empty canvas stays put, so that the first
  // step lands where it was dropped instead of jumping to the centre.
  const [fitOnOpen] = useState(() => useEditor.getState().nodes.length > 0);

  // Actions are stable for the lifetime of the store, so the flow never sees new callbacks.
  const { onNodesChange, onEdgesChange, connect, isValidConnection } = useEditor.getState();

  const onDragOver = useCallback((event: DragEvent) => {
    if (event.dataTransfer.types.includes(NODE_TYPE_MIME)) {
      event.preventDefault();
      event.dataTransfer.dropEffect = 'copy';
    }
  }, []);

  const onDrop = useCallback(
    (event: DragEvent) => {
      const typeId = event.dataTransfer.getData(NODE_TYPE_MIME);
      if (!typeId) return;
      event.preventDefault();
      const position = screenToFlowPosition({ x: event.clientX, y: event.clientY });
      // Drop the node with its header under the pointer rather than its corner.
      useEditor.getState().addNode(typeId, { x: position.x - 104, y: position.y - 22 });
    },
    [screenToFlowPosition],
  );

  return (
    <ReactFlow<StepNode, StepEdge>
      nodes={nodes}
      edges={edges}
      nodeTypes={NODE_TYPES}
      onNodesChange={onNodesChange}
      onEdgesChange={onEdgesChange}
      onConnect={connect}
      isValidConnection={isValidConnection}
      onDragOver={onDragOver}
      onDrop={onDrop}
      deleteKeyCode={DELETE_KEYS}
      defaultEdgeOptions={EDGE_OPTIONS}
      fitView={fitOnOpen}
      fitViewOptions={FIT_VIEW}
      minZoom={0.2}
      maxZoom={2}
      snapToGrid
      snapGrid={[8, 8]}
      onlyRenderVisibleElements
      aria-label="Workflow canvas"
    >
      <Background gap={16} />
      <Controls showInteractive={false} />
      <MiniMap pannable zoomable className="@max-2xl:hidden" style={MINIMAP_STYLE} />
    </ReactFlow>
  );
}
