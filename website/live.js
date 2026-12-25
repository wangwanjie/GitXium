/**
 * The pictures whose buttons work. Every state is a real picture of the application after that step.
 * Boxes are [x, y, width, height] in points of the picture; `to` is the state behind the button.
 * `center` is what a phone scrolls to, if that is not the first button.
 */
const UNDO = [1212, 44, 28, 26];
const TOAST = [1188, 674, 46, 24];

function history(words, dialogs) {
  const [first, second] = dialogs;
  const { undo, confirm, cancel, redo, again, say } = words;
  return {
    size: [1280, 801],
    states: [
      { say: say[0], next: undo, spots: [{ box: UNDO, label: undo, to: 1 }] },
      { say: say[1], next: confirm, center: 640, spots: [{ box: first.confirm, label: confirm, to: 2 }, { box: first.cancel, label: cancel, to: 0 }] },
      { say: say[2], next: undo, spots: [{ box: UNDO, label: undo, to: 3 }, { box: TOAST, label: redo, to: 0 }] },
      { say: say[3], next: confirm, center: 640, spots: [{ box: second.confirm, label: confirm, to: 4 }, { box: second.cancel, label: cancel, to: 2 }] },
      { say: say[4], next: redo, spots: [{ box: TOAST, label: redo, to: 5 }] },
      { say: say[5], next: again, nextTo: 0, spots: [{ box: UNDO, label: undo, to: 3 }, { box: TOAST, label: undo, to: 3 }] },
    ],
  };
}

function merge(labels, boxes, say) {
  const spots = labels.map((label, index) => ({ box: boxes[index], label, to: index + 1 }));
  return { size: [736, 662], states: say.map((text) => ({ say: text, spots })) };
}

export const LIVE = {
  zh: {
    history: history({
      undo: "撤销",
      confirm: "确认撤销",
      cancel: "取消",
      redo: "重做",
      again: "从头再来",
      say: [
        "这张图可以点。Agent 刚提交了一次，之后又打了个标签。从右上角的撤销开始试。",
        "撤销之前，先列出会发生什么。",
        "标签没了，提交还在。再撤销一步，就轮到 Agent 的提交。",
        "这次要移动 main，所以列得更细。",
        "提交退掉了。它改的文件没有丢，变成了未提交的更改。",
        "提交又回来了。",
      ],
    }, [
      { confirm: [814, 238, 51, 28], cancel: [759, 238, 48, 28] },
      { confirm: [814, 350, 51, 28], cancel: [759, 350, 48, 28] },
    ]),
    merge: merge(["用当前分支", "用合入的分支", "两边都要"], [[62, 175, 84, 23], [152, 175, 97, 23], [256, 175, 71, 23]], [
      "第一处冲突还没有选。",
      "用了左边：250 g 面粉，350 ml 牛奶。",
      "用了右边：180 g 燕麦粉，300 ml 燕麦奶。",
      "两边都留下了，多出来的行可以在中间直接删。",
    ]),
  },
  en: {
    history: history({
      undo: "Undo",
      confirm: "Confirm undo",
      cancel: "Cancel",
      redo: "Redo",
      again: "Start over",
      say: [
        "You can click this picture. An agent has just made a commit, and a tag was added after it. Start with undo at the top right.",
        "Before anything is undone, you see what will happen.",
        "The tag is gone, the commit is still there. Undo once more and it is the agent's commit's turn.",
        "This one moves main, so the list is longer.",
        "The commit is gone. The file it added is not lost, it is an uncommitted change now.",
        "And the commit is back.",
      ],
    }, [
      { confirm: [811, 257, 52, 28], cancel: [740, 257, 63, 28] },
      { confirm: [811, 392, 52, 28], cancel: [740, 392, 63, 28] },
    ]),
    merge: merge(["Use: Current branch", "Use: Branch being merged", "Use both"], [[100, 205, 141, 23], [248, 205, 180, 23], [435, 205, 73, 23]], [
      "The first conflict is still open.",
      "Took the left side: 250 g flour, 350 ml milk.",
      "Took the right side: 180 g oat flour, 300 ml oat milk.",
      "Kept both. Delete the extra lines in the middle.",
    ]),
  },
};
