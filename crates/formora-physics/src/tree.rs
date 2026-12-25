//! A balanced tree of bounding boxes. An insertion or removal costs the height of the tree,
//! so a change of the world does not cost more in a large world. The acceleration structure of
//! the library has no such update.
use rapier3d_f64::prelude::{Aabb, BoundingVolume};
use std::collections::BTreeMap;

/// The two parts of a collider handle.
pub(crate) type Key = (u32, u32);

const NONE: usize = usize::MAX;

#[derive(Clone)]
struct Node {
    aabb: Aabb,
    parent: usize,
    /// `NONE` in a leaf.
    children: [usize; 2],
    height: u32,
    key: Key,
}

pub(crate) struct Tree {
    nodes: Vec<Node>,
    free: Vec<usize>,
    root: usize,
    leaves: BTreeMap<Key, usize>,
}

impl Default for Tree {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            free: Vec::new(),
            root: NONE,
            leaves: BTreeMap::new(),
        }
    }
}

impl Tree {
    pub(crate) fn contains(&self, key: Key) -> bool {
        self.leaves.contains_key(&key)
    }

    pub(crate) fn aabb(&self, key: Key) -> Option<Aabb> {
        self.leaves.get(&key).map(|&leaf| self.nodes[leaf].aabb)
    }

    fn allocate(&mut self, node: Node) -> usize {
        match self.free.pop() {
            Some(at) => {
                self.nodes[at] = node;
                at
            }
            None => {
                self.nodes.push(node);
                self.nodes.len() - 1
            }
        }
    }

    /// Adds a leaf, or moves the leaf of the key.
    pub(crate) fn set(&mut self, key: Key, aabb: Aabb) {
        if self.aabb(key) == Some(aabb) {
            return;
        }
        self.remove(key);
        let leaf = self.allocate(Node {
            aabb,
            parent: NONE,
            children: [NONE; 2],
            height: 0,
            key,
        });
        self.leaves.insert(key, leaf);
        if self.root == NONE {
            self.root = leaf;
            return;
        }
        // Down to the leaf whose box grows the least.
        let mut sibling = self.root;
        while self.nodes[sibling].height > 0 {
            let grows = self.nodes[sibling].children.map(|child| {
                let child = &self.nodes[child].aabb;
                half_area(&child.merged(&aabb)) - half_area(child)
            });
            sibling = self.nodes[sibling].children[usize::from(grows[1] < grows[0])];
        }
        let above = self.nodes[sibling].parent;
        let parent = self.allocate(Node {
            aabb: self.nodes[sibling].aabb.merged(&aabb),
            parent: above,
            children: [sibling, leaf],
            height: 1,
            key,
        });
        self.nodes[sibling].parent = parent;
        self.nodes[leaf].parent = parent;
        self.replace_child(above, sibling, parent);
        self.repair(parent);
    }

    pub(crate) fn remove(&mut self, key: Key) {
        let Some(leaf) = self.leaves.remove(&key) else {
            return;
        };
        self.free.push(leaf);
        let parent = self.nodes[leaf].parent;
        if parent == NONE {
            self.root = NONE;
            return;
        }
        let [a, b] = self.nodes[parent].children;
        let sibling = if a == leaf { b } else { a };
        let above = self.nodes[parent].parent;
        self.nodes[sibling].parent = above;
        self.replace_child(above, parent, sibling);
        self.free.push(parent);
        self.repair(above);
    }

    fn replace_child(&mut self, parent: usize, old: usize, new: usize) {
        if parent == NONE {
            self.root = new;
        } else {
            let slot = usize::from(self.nodes[parent].children[1] == old);
            self.nodes[parent].children[slot] = new;
        }
    }

    fn update(&mut self, at: usize) {
        let [a, b] = self.nodes[at].children;
        self.nodes[at].aabb = self.nodes[a].aabb.merged(&self.nodes[b].aabb);
        self.nodes[at].height = 1 + self.nodes[a].height.max(self.nodes[b].height);
    }

    /// Refits and balances from `at` to the root.
    fn repair(&mut self, mut at: usize) {
        while at != NONE {
            at = self.balance(at);
            self.update(at);
            at = self.nodes[at].parent;
        }
    }

    /// An AVL rotation where one side is two levels higher. Returns the node that is at this place.
    fn balance(&mut self, at: usize) -> usize {
        let children = self.nodes[at].children;
        let [a, b] = children.map(|child| self.nodes[child].height);
        if a.abs_diff(b) < 2 {
            return at;
        }
        let high = usize::from(b > a);
        let up = children[high];
        let [x, y] = self.nodes[up].children;
        let (keep, give) = if self.nodes[x].height >= self.nodes[y].height {
            (x, y)
        } else {
            (y, x)
        };
        let above = self.nodes[at].parent;
        self.replace_child(above, at, up);
        self.nodes[up].parent = above;
        self.nodes[up].children = [at, keep];
        self.nodes[at].parent = up;
        self.nodes[at].children[high] = give;
        self.nodes[give].parent = at;
        self.update(at);
        self.update(up);
        up
    }

    /// Calls `visit` for each node from the root: with its box, and with the key if it is a leaf.
    /// It goes below a node only if the call returns true.
    pub(crate) fn walk(&self, mut visit: impl FnMut(&Aabb, Option<Key>) -> bool) {
        let mut stack = Vec::new();
        if self.root != NONE {
            stack.push(self.root);
        }
        while let Some(at) = stack.pop() {
            let node = &self.nodes[at];
            let leaf = node.height == 0;
            if visit(&node.aabb, leaf.then_some(node.key)) && !leaf {
                stack.extend(node.children);
            }
        }
    }

    /// The keys of the leaves whose boxes meet `aabb`, sorted.
    pub(crate) fn overlapping(&self, aabb: &Aabb) -> Vec<Key> {
        let mut found = Vec::new();
        self.walk(|node, key| {
            let meets = node.intersects(aabb);
            found.extend(key.filter(|_| meets));
            meets
        });
        found.sort_unstable();
        found
    }
}

/// Half the surface of a box: how likely a ray or a box is to meet it.
fn half_area(aabb: &Aabb) -> f64 {
    let e = aabb.extents();
    e.x * e.y + e.y * e.z + e.z * e.x
}

#[cfg(test)]
mod tests {
    use super::*;
    use rapier3d_f64::prelude::Point;

    fn cube(i: u32) -> Aabb {
        // Scattered, with many near neighbours.
        let at = |k: u32| f64::from(i.wrapping_mul(k) % 97) / 4.0;
        let low = Point::new(at(31), at(57), at(73));
        Aabb::new(low, low + rapier3d_f64::na::Vector3::repeat(1.0))
    }

    #[test]
    fn stays_balanced_and_complete_through_changes() {
        let mut tree = Tree::default();
        let mut kept = BTreeMap::new();
        for i in 0..2000 {
            tree.set((i, 0), cube(i));
            kept.insert((i, 0), cube(i));
        }
        for i in (0..2000).step_by(3) {
            tree.remove((i, 0));
            kept.remove(&(i, 0));
        }
        for i in (1..2000).step_by(3) {
            tree.set((i, 0), cube(i + 5000));
            kept.insert((i, 0), cube(i + 5000));
        }
        // An AVL tree is at most 1.44 log2 of its size high.
        assert!(tree.nodes[tree.root].height <= 16);
        for i in 0..50 {
            let probe = cube(i + 9000);
            let expected: Vec<Key> = kept
                .iter()
                .filter(|(_, aabb)| aabb.intersects(&probe))
                .map(|(&key, _)| key)
                .collect();
            assert_eq!(tree.overlapping(&probe), expected);
        }
        for key in kept.into_keys() {
            tree.remove(key);
        }
        assert_eq!(tree.root, NONE);
        assert!(tree.overlapping(&cube(0)).is_empty());
    }
}
