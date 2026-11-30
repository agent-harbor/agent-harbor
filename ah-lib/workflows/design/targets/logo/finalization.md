Extract the pure SVG from the winning prototype and clean the markup: remove the HTML
wrapper, inline the CSS it depends on, and drop attributes that served only the preview.
The result is a production-ready `logo.svg` that stands on its own.

Before delivering it, render `logo.svg` on its own, and any component in a page of the
substrate, at the preview's sizes and compare the screenshots with the selected preview. A
difference in colour, type or geometry means a dependency was lost: restore it and render
again.

If the developer asked for it, package the SVG as a component in the project's substrate —
a React or SolidJS component, for example — keeping the standalone `logo.svg` as the source
of truth.
