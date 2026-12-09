import type { ClassInfo } from "../lib/schema";
import type { Model } from "../lib/yaml-doc";
import { ObjectEditor } from "./ObjectEditor";
import { OutputsEditor } from "./OutputsEditor";

interface ClassEditorProps {
  classInfo: ClassInfo;
  model: Model;
  updateModel: (key: string, value: unknown) => void;
}

/** The editor for one top-level schema class: a list of instances or a single object. */
export function ClassEditor({ classInfo, model, updateModel }: ClassEditorProps) {
  const key = classInfo.key;
  const instances = (): unknown[] => {
    const val = model[key];
    return Array.isArray(val) ? val : [];
  };

  if (key === "outputs") {
    // Dedicated output variable picker
    return (
      <OutputsEditor
        instances={instances()}
        onUpdate={(updated) => updateModel("outputs", updated.length > 0 ? updated : undefined)}
      />
    );
  }

  if (!classInfo.isArray) {
    return (
      <ObjectEditor
        classInfo={classInfo}
        instances={model[key] !== undefined ? [model[key] as Record<string, unknown>] : [{}]}
        model={model}
        onUpdate={(_idx, updated) => updateModel(key, updated)}
        onAdd={() => {}}
        onDuplicate={() => {}}
        onDelete={() => {}}
        onMove={() => {}}
      />
    );
  }

  return (
    <ObjectEditor
      classInfo={classInfo}
      instances={instances() as Record<string, unknown>[]}
      model={model}
      onUpdate={(idx, updated) => {
        const arr = [...instances()];
        arr[idx] = updated;
        updateModel(key, arr);
      }}
      onAdd={() => {
        const arr = [...instances()];
        const newObj: Record<string, unknown> = {};
        const schema = classInfo.itemSchema;
        if (schema.properties) {
          for (const f of Object.values(schema.properties)) {
            if (f.constValue !== undefined) newObj[f.name] = f.constValue;
            else if (f.required && f.default !== undefined) newObj[f.name] = f.default;
            else if (f.required && f.type === "string") newObj[f.name] = "";
          }
        }
        arr.push(newObj);
        updateModel(key, arr);
      }}
      onDuplicate={(idx) => {
        const arr = [...instances()];
        const dup = JSON.parse(JSON.stringify(arr[idx]));
        if (dup.name) dup.name = dup.name + " (copy)";
        arr.splice(idx + 1, 0, dup);
        updateModel(key, arr);
      }}
      onDelete={(idx) => {
        const arr = [...instances()];
        arr.splice(idx, 1);
        updateModel(key, arr.length > 0 ? arr : undefined);
      }}
      onMove={(idx, direction) => {
        const arr = [...instances()];
        const newIdx = direction === "up" ? idx - 1 : idx + 1;
        if (newIdx < 0 || newIdx >= arr.length) return;
        [arr[idx], arr[newIdx]] = [arr[newIdx], arr[idx]];
        updateModel(key, arr);
      }}
    />
  );
}
