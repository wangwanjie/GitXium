/**
 * The pictures whose buttons work. Every state is a real picture of the application after that step.
 * Boxes are [x, y, width, height] in points of the picture; `to` is the state behind the button.
 * `center` is what a phone scrolls to, if that is not the first button.
 */
const UNDO = [1214, 44, 28, 28];
const TOAST = [1185, 674, 52, 26];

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
  return { size: [731, 652], states: say.map((text) => ({ say: text, spots })) };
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
      { confirm: [815, 236, 50, 33], cancel: [760, 236, 51, 33] },
      { confirm: [815, 348, 50, 33], cancel: [760, 348, 51, 33] },
    ]),
    merge: merge(["用当前分支", "用合入的分支", "两边都要"], [[66, 204, 83, 23], [156, 204, 96, 23], [260, 204, 70, 23]], [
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
      { confirm: [809, 256, 56, 34], cancel: [739, 256, 66, 34] },
      { confirm: [809, 390, 56, 34], cancel: [739, 390, 66, 34] },
    ]),
    merge: merge(["Use: Current branch", "Use: Branch being merged", "Use both"], [[102, 204, 141, 23], [251, 204, 180, 23], [438, 204, 73, 23]], [
      "The first conflict is still open.",
      "Took the left side: 250 g flour, 350 ml milk.",
      "Took the right side: 180 g oat flour, 300 ml oat milk.",
      "Kept both. Delete the extra lines in the middle.",
    ]),
  },
};
