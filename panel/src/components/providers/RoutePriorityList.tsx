import { useState } from 'react';
import type { RouteRow } from '../../providersApi';

interface RoutePriorityListProps {
  routes: RouteRow[];
  onReorder: (task: string, routeIds: string[]) => Promise<void>;
}

export function RoutePriorityList({
  routes,
  onReorder,
}: RoutePriorityListProps): React.JSX.Element {
  const [draggingId, setDraggingId] = useState<string | null>(null);
  const tasks: string[] = [];
  for (const route of routes) {
    if (!tasks.includes(route.task)) tasks.push(route.task);
  }

  const move = (task: string, rows: RouteRow[], fromId: string, toIndex: number): void => {
    const ids = rows.map((row) => row.id);
    const fromIndex = ids.indexOf(fromId);
    if (fromIndex === -1 || toIndex < 0 || toIndex >= ids.length || toIndex === fromIndex) return;
    const [moved] = ids.splice(fromIndex, 1);
    if (moved === undefined) return;
    ids.splice(toIndex, 0, moved);
    void onReorder(task, ids);
  };

  const dropOn = (task: string, rows: RouteRow[], targetId: string): void => {
    if (draggingId === null) return;
    const targetIndex = rows.findIndex((row) => row.id === targetId);
    const draggedId = draggingId;
    setDraggingId(null);
    move(task, rows, draggedId, targetIndex);
  };

  return (
    <section aria-labelledby="route-priority-title" className="card">
      <h2 id="route-priority-title">Route priority</h2>
      <p className="muted">
        Drag rows, or use Move up / Move down, to set the failover order per task. Changes save
        immediately and hot-reload the router.
      </p>
      {tasks.length === 0 && <p className="muted">No routes configured.</p>}
      {tasks.map((task) => {
        const rows = routes.filter((route) => route.task === task);
        return (
          <div key={task} className="route-task">
            <h3 id={`task-${task}`}>{task}</h3>
            <ol className="route-list" aria-labelledby={`task-${task}`}>
              {rows.map((route, index) => (
                <li
                  key={route.id}
                  className={`route-row${draggingId === route.id ? ' dragging' : ''}`}
                  draggable
                  onDragStart={() => setDraggingId(route.id)}
                  onDragEnd={() => setDraggingId(null)}
                  onDragOver={(event) => event.preventDefault()}
                  onDrop={(event) => {
                    event.preventDefault();
                    dropOn(task, rows, route.id);
                  }}
                >
                  <span className="route-handle" aria-hidden="true">
                    ⋮⋮
                  </span>
                  <span className="route-provider">{route.provider_name}</span>
                  <span className="muted">{route.model}</span>
                  <span className="muted">
                    level {route.level} · priority {route.priority}
                  </span>
                  <span className="route-moves">
                    <button
                      type="button"
                      className="secondary"
                      aria-label={`Move ${route.provider_name} up in ${task}`}
                      disabled={index === 0}
                      onClick={() => move(task, rows, route.id, index - 1)}
                    >
                      ↑
                    </button>
                    <button
                      type="button"
                      className="secondary"
                      aria-label={`Move ${route.provider_name} down in ${task}`}
                      disabled={index === rows.length - 1}
                      onClick={() => move(task, rows, route.id, index + 1)}
                    >
                      ↓
                    </button>
                  </span>
                </li>
              ))}
            </ol>
          </div>
        );
      })}
    </section>
  );
}
