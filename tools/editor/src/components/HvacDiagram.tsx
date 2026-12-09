import { useMemo, useCallback, memo } from "react";
import {
  ReactFlow,
  Background,
  Controls,
  MiniMap,
  type Node,
  type Edge,
  type NodeProps,
  Handle,
  Position,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import dagre from "@dagrejs/dagre";
import {
  NODE_COLORS,
  type HvacNodeData,
  type HvacGraph,
} from "../lib/hvac-graph";
import { getHvacIconSvg } from "../lib/hvac-icons";
import { useChartTheme, withAlpha } from "../lib/chart-theme";

/* ------------------------------------------------------------------ */
/*  Dagre layout                                                       */
/* ------------------------------------------------------------------ */

function applyDagreLayout(
  nodes: Node<HvacNodeData>[],
  edges: Edge[]
): Node<HvacNodeData>[] {
  if (nodes.length === 0) return [];

  const nodeIds = new Set(nodes.map((n) => n.id));
  const subEdges = edges.filter(
    (e) => nodeIds.has(e.source) && nodeIds.has(e.target)
  );

  const g = new dagre.graphlib.Graph();
  g.setDefaultEdgeLabel(() => ({}));
  g.setGraph({
    rankdir: "LR",
    nodesep: 50,
    ranksep: 100,
    marginx: 30,
    marginy: 30,
  });

  for (const node of nodes) {
    g.setNode(node.id, { width: 180, height: 60 });
  }
  for (const edge of subEdges) {
    g.setEdge(edge.source, edge.target);
  }

  dagre.layout(g);

  return nodes.map((node) => {
    const pos = g.node(node.id);
    return {
      ...node,
      position: {
        x: (pos?.x ?? 0) - 90,
        y: (pos?.y ?? 0) - 30,
      },
    };
  });
}

/* ------------------------------------------------------------------ */
/*  Custom HVAC Node                                                   */
/* ------------------------------------------------------------------ */

const HvacNode = memo(function HvacNode({
  data,
}: NodeProps<Node<HvacNodeData>>) {
  const color = NODE_COLORS[data.hvacType] ?? "var(--text-muted)";
  const iconSvg = getHvacIconSvg(data.hvacType);

  const tooltip = Object.entries(data.properties)
    .map(([k, v]) => `${k}: ${v}`)
    .join("\n");

  return (
    <div
      className="hvac-node"
      style={{ borderColor: color }}
      title={tooltip || data.label}
    >
      <Handle type="target" position={Position.Left} className="hvac-handle" />
      <svg
        className="hvac-node-icon-svg"
        viewBox="0 0 20 20"
        width="24"
        height="24"
        style={{ color }}
        dangerouslySetInnerHTML={{ __html: iconSvg }}
      />
      <div className="hvac-node-content">
        <div className="hvac-node-label">{data.label}</div>
        {data.sublabel && (
          <div className="hvac-node-sublabel">{data.sublabel}</div>
        )}
        {data.plantLoopRef && (
          <div className="hvac-node-badge hvac-badge-water">
            {"\uD83D\uDCA7"} {data.plantLoopRef}
          </div>
        )}
        {data.airLoopRef && (
          <div className="hvac-node-badge hvac-badge-air">
            {"\uD83C\uDF2C\uFE0F"} {data.airLoopRef}
          </div>
        )}
      </div>
      <Handle
        type="source"
        position={Position.Right}
        className="hvac-handle"
      />
    </div>
  );
});

const nodeTypes = { hvacNode: HvacNode };

/* ------------------------------------------------------------------ */
/*  Main component                                                     */
/* ------------------------------------------------------------------ */

interface HvacDiagramProps {
  graph: HvacGraph;
  onNodeClick?: (componentName: string) => void;
}

export function HvacDiagram({ graph, onNodeClick }: HvacDiagramProps) {
  // Re-renders the minimap when the theme changes
  const theme = useChartTheme();
  const { nodes: layoutNodes, edges: layoutEdges } = useMemo(() => {
    const laid = applyDagreLayout(graph.nodes, graph.edges);
    // Filter edges to only valid nodes
    const validIds = new Set(laid.map((n) => n.id));
    const validEdges = graph.edges.filter(
      (e) => validIds.has(e.source) && validIds.has(e.target)
    );
    return { nodes: laid, edges: validEdges };
  }, [graph]);

  const handleNodeClick = useCallback(
    (_: React.MouseEvent, node: Node) => {
      const data = node.data as HvacNodeData;
      if (onNodeClick && data?.componentName) {
        onNodeClick(data.componentName);
      }
    },
    [onNodeClick]
  );

  if (layoutNodes.length === 0) {
    return (
      <div className="hvac-empty">
        <p>No components to display.</p>
      </div>
    );
  }

  return (
    <div className="hvac-diagram-container">
      <ReactFlow
        nodes={layoutNodes}
        edges={layoutEdges}
        nodeTypes={nodeTypes}
        onNodeClick={handleNodeClick}
        fitView
        fitViewOptions={{ padding: 0.15 }}
        minZoom={0.1}
        maxZoom={2}
        proOptions={{ hideAttribution: true }}
        nodesDraggable={false}
        nodesConnectable={false}
        elementsSelectable={true}
      >
        <Background color="var(--border)" gap={20} size={1} />
        <Controls
          showInteractive={false}
          style={{ background: "var(--bg-secondary)", borderColor: "var(--border)" }}
        />
        <MiniMap
          nodeColor={(node) => {
            const d = node.data as HvacNodeData;
            return resolveCssColor(NODE_COLORS[d?.hvacType] ?? "var(--text-muted)");
          }}
          style={{
            background: "var(--bg-primary)",
            border: "1px solid var(--border)",
          }}
          maskColor={withAlpha(theme.background, 0.7)}
        />
      </ReactFlow>
    </div>
  );
}

/** The value of a `var(--name)` colour, for the minimap, which sets colours as SVG attributes. */
function resolveCssColor(color: string): string {
  const m = /^var\((--[\w-]+)\)$/.exec(color);
  if (!m) return color;
  return getComputedStyle(document.documentElement).getPropertyValue(m[1]).trim() || color;
}
