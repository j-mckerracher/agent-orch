import { glimpseOf, splitRoutine, type Field } from "./actionCardModel";
import "./ProposalFields.css";

/** A field's value: text as it is, a body with its whitespace kept, or one item per line of a list. */
function FullValue({ field }: { field: Field }) {
  if (typeof field.value !== "string") {
    return (
      <ul>
        {field.value.map((line, index) => (
          <li key={index}>{line}</li>
        ))}
      </ul>
    );
  }
  return field.preformatted ? <pre className="ui-preformatted">{field.value}</pre> : field.value;
}

function Value({ field }: { field: Field }) {
  const full = <FullValue field={field} />;
  const glimpse = glimpseOf(field.value);
  if (glimpse === null) return full;
  return (
    <details className="pf-long">
      <summary>
        {glimpse}
        <span className="pf-show"> Show all</span>
      </summary>
      {full}
    </details>
  );
}

/**
 * A proposal's fields for a Details section: the ones that decide an approval, with long text cut to its start, then the
 * routine ones under "More fields". Nothing is dropped; every value is one click away.
 */
export function ProposalFields({ fields, className, rowClassName }: { fields: readonly Field[]; className: string; rowClassName?: string }) {
  const { main, routine } = splitRoutine(fields);
  const list = (items: readonly Field[]) => (
    <dl className={className}>
      {items.map((item) => (
        <div key={item.label} className={rowClassName}>
          <dt>{item.label}</dt>
          <dd>
            <Value field={item} />
          </dd>
        </div>
      ))}
    </dl>
  );
  return (
    <>
      {list(main)}
      {routine.length > 0 && (
        <details className="pf-routine">
          <summary>More fields</summary>
          {list(routine)}
        </details>
      )}
    </>
  );
}
